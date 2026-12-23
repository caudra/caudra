use std::fs::{self, File, Metadata};
use std::io;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_files::fs::confined::{self, EntryKind, Root};
use caudra_files::quick_open::{self, MAX_MATCHES, PathMatcher};
use http::header::{
    ACCEPT_RANGES, CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    IF_RANGE, RANGE, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use url::form_urlencoded;

use super::preview::{VERSION_FIELD, VersionQuery, at_version};
use super::{Access, ApiError, PLAY_PATH, SVG_FRAME_PATH, file_scope, run};
use crate::auth::Principal;
use crate::link::Selection;
use crate::media::{self, FrameTicketReply, Kind, PlayTicketReply, TicketQuery};
use crate::node::NodeState;
use crate::routes::NO_SNIFF;

pub(super) use caudra_diff::wire::content_hash as hash;

pub(super) const STALE: &str = "The file changed since it was read; reload it before saving";
pub(super) const DIRECTORY_CONTENTS: &str = "A folder cannot be created with contents";
pub(super) const EMPTY_PATH: &str = "A file path is required";
const RANGE_ERROR: &str = "Request one satisfiable bytes range";
pub(crate) const BINARY_HEADER: HeaderName = HeaderName::from_static("x-caudra-binary");
pub(crate) const HASH_HEADER: HeaderName = HeaderName::from_static("x-caudra-content-hash");
const MAX_QUERY_BYTES: usize = 4096;
const QUICK_LIMIT: usize = 50;
const IMAGE_TYPE: &str = "image/";
const OCTET_STREAM: &str = "application/octet-stream";
const SANDBOX: &str = "sandbox; default-src 'none'";
/// What starts a weak entity tag.
pub(super) const WEAK_PREFIX: &str = "W/";
const ANY_TAG: &str = "*";
const TAG_SEPARATOR: char = ',';
/// Names the notes the web workbench keeps beside a file: `photo.png.caudra.json`.
const SIDECAR_SUFFIX: &str = ".caudra.json";

#[derive(Default, Deserialize)]
pub(super) struct FileQuery {
    #[serde(default)]
    pub path: String,
}

#[derive(Serialize)]
pub(super) struct TreeEntry {
    pub path: String,
    pub kind: EntryKind,
    pub symlink: bool,
    pub bytes: u64,
    pub modified_ms: Option<u64>,
    pub ignored: bool,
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
}

#[derive(Deserialize)]
pub(super) struct PlayRequest {
    #[serde(flatten)]
    file: FileQuery,
    /// The version of the file the ticket plays alone. Without one it plays
    /// the file as it is at each request.
    v: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct BytesQuery {
    path: String,
    /// The hash of the file the bytes replace. Without one they make a new file.
    expected_hash: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct CreateRequest {
    path: String,
    #[serde(default)]
    directory: bool,
    contents: Option<String>,
    #[serde(default)]
    parents: bool,
}

#[derive(Deserialize)]
pub(super) struct TransferRequest {
    from: String,
    to: String,
    /// Takes the place of an entry at `to`, which goes for good.
    #[serde(default)]
    replace: bool,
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
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Json<TreeReply>, ApiError> {
    run(state, id, Access::Read, move |root, _| {
        let (entries, truncated) = root.tree(&query.path)?;
        Ok(Json(TreeReply {
            entries: entries
                .into_iter()
                .map(|entry| TreeEntry {
                    path: entry.path,
                    kind: entry.kind,
                    symlink: entry.symlink,
                    bytes: entry.bytes,
                    modified_ms: entry.modified_ms,
                    ignored: entry.ignored,
                })
                .collect(),
            truncated,
        }))
    })
    .await
}

/// Whether `headers` ask for a body the client already holds as `etag`,
/// compared weakly as `If-None-Match` is (RFC 9110).
pub(super) fn not_modified(headers: &HeaderMap, etag: &str) -> bool {
    let held = opaque(etag);
    headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(TAG_SEPARATOR)
                .map(str::trim)
                .any(|tag| tag == ANY_TAG || opaque(tag) == held)
        })
}

fn opaque(tag: &str) -> &str {
    tag.strip_prefix(WEAK_PREFIX).unwrap_or(tag)
}

fn binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || str::from_utf8(bytes).is_err()
}

fn raster_or_pdf(kind: Kind) -> bool {
    kind == media::PDF_KIND || kind.0.starts_with(IMAGE_TYPE) && kind != media::SVG_KIND
}

/// The type a raster image or PDF sniffs as; any other file is text or bytes.
fn content_type(bytes: &[u8]) -> &'static str {
    let kind = media::content_type(bytes);
    if raster_or_pdf(kind) {
        kind.0
    } else if binary(bytes) {
        OCTET_STREAM
    } else {
        "text/plain; charset=utf-8"
    }
}

/// The type a raster image, PDF, audio or video sniffs as; anything else is
/// bytes, whose viewer the client picks from the path.
pub(super) fn preview_type(bytes: &[u8]) -> &'static str {
    let kind = media::content_type(bytes);
    if raster_or_pdf(kind) || media::playable(kind) {
        kind.0
    } else {
        OCTET_STREAM
    }
}

pub(super) async fn read(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    run(state, id, Access::Read, move |root, _| {
        require_file(root, &query.path)?;
        let bytes = root.read_whole(&query.path)?;
        let digest = hash(&bytes);
        let binary = binary(&bytes);
        let content_type = content_type(&bytes);
        let mut response = bytes_response(bytes, &headers, content_type, &format!("\"{digest}\""))?;
        let sent = response.headers_mut();
        sent.insert(
            HASH_HEADER,
            HeaderValue::from_str(&digest).map_err(ApiError::bad)?,
        );
        sent.insert(
            BINARY_HEADER,
            HeaderValue::from_static(if binary { "true" } else { "false" }),
        );
        Ok(response)
    })
    .await
}

/// `bytes` as `etag` names them, sandboxed: nothing when `headers` say the
/// client holds them, else the one range they ask for or the whole.
pub(super) fn bytes_response(
    bytes: Vec<u8>,
    headers: &HeaderMap,
    content_type: &'static str,
    etag: &str,
) -> Result<Response, ApiError> {
    let mut response = if not_modified(headers, etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let requested = headers
            .get(RANGE)
            .filter(|_| headers.get(IF_RANGE).is_none_or(|value| value == etag));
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
            None => bytes.into_response(),
        };
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
        response
    };
    let sent = response.headers_mut();
    sent.insert(ETAG, HeaderValue::from_str(etag).map_err(ApiError::bad)?);
    sent.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    sent.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX));
    sent.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static(NO_SNIFF));
    Ok(response)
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

pub(super) fn require_file(root: &Root, path: &str) -> Result<(), ApiError> {
    if path.is_empty() {
        return Err(ApiError::bad(EMPTY_PATH));
    }
    root.resolve(path)?;
    Ok(())
}

pub(super) async fn play_ticket(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    Json(request): Json<PlayRequest>,
) -> Result<Json<PlayTicketReply>, ApiError> {
    let scope = play_scope(
        &state.frame_prefix,
        &id,
        &request.file.path,
        request.v.as_deref(),
    );
    run(Arc::clone(&state), id, Access::Read, move |root, _| {
        let (_, metadata, _) = playable(root, &request.file)?;
        request
            .v
            .map_or(Ok(()), |expected| at_version(&metadata, &expected))
    })
    .await?;
    Ok(Json(media::play_ticket_reply(
        &state.auth,
        scope,
        holder,
        selection.instance.as_deref(),
    )?))
}

/// A project file's audio or video for a media element that sends a playback
/// ticket, in the range it asks for, until the ticket's device signs out, and
/// only while the file is at the version the ticket names, when it names one.
/// The file is open before the reply streams, so the reply holds no claim on
/// the worktree.
pub(super) async fn play(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    Query(version): Query<VersionQuery>,
    Query(ticket): Query<TicketQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let scope = play_scope(&state.frame_prefix, &id, &query.path, version.v.as_deref());
    let closed = state
        .auth
        .admit_playback_ticket(ticket.ticket(), &scope, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let (file, metadata, kind) = run(state, id, Access::Read, move |root, _| {
        let played = playable(root, &query)?;
        if let Some(expected) = &version.v {
            at_version(&played.1, expected)?;
        }
        Ok(played)
    })
    .await?;
    let response = media::ranged(
        file,
        metadata.len(),
        None,
        &headers,
        closed.cancelled_owned(),
    )
    .await?;
    Ok(media::playback(response, kind))
}

/// Where a play ticket for the file at `path` opens it: at `version` alone,
/// when it names one.
pub(crate) fn play_scope(prefix: &str, id: &str, path: &str, version: Option<&str>) -> String {
    let scope = file_scope(prefix, PLAY_PATH, id, path);
    match version {
        Some(version) => format!(
            "{scope}&{}",
            form_urlencoded::Serializer::new(String::new())
                .append_pair(VERSION_FIELD, version)
                .finish()
        ),
        None => scope,
    }
}

fn playable(root: &Root, query: &FileQuery) -> Result<(File, Metadata, Kind), ApiError> {
    sniffed(root, query, media::playable, media::NOT_PLAYABLE)
}

/// The file `query` names, open at its start, with its metadata and the kind
/// it sniffs as, refused with 415 and `refusal` unless `admits` that kind.
pub(super) fn sniffed(
    root: &Root,
    query: &FileQuery,
    admits: impl Fn(Kind) -> bool,
    refusal: &'static str,
) -> Result<(File, Metadata, Kind), ApiError> {
    require_file(root, &query.path)?;
    let mut file = root.open(&query.path)?;
    let metadata = file.metadata().map_err(confined::Error::from)?;
    let kind = media::sniff(&mut file).map_err(confined::Error::from)?;
    if !admits(kind) {
        return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, refusal));
    }
    Ok((file, metadata, kind))
}

pub(super) async fn svg_frame_ticket(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    Json(request): Json<FileQuery>,
) -> Result<Json<FrameTicketReply>, ApiError> {
    let scope = file_scope(&state.frame_prefix, SVG_FRAME_PATH, &id, &request.path);
    run(Arc::clone(&state), id, Access::Read, move |root, _| {
        svg(root, &request).map(drop)
    })
    .await?;
    Ok(Json(media::frame_ticket_reply(
        &state.auth,
        scope,
        holder,
        selection.instance.as_deref(),
    )?))
}

pub(super) async fn svg_frame(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    Query(ticket): Query<TicketQuery>,
) -> Result<Response, ApiError> {
    let scope = file_scope(&state.frame_prefix, SVG_FRAME_PATH, &id, &query.path);
    state
        .auth
        .redeem_workbench_ticket(ticket.ticket(), &scope, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let bytes = run(state, id, Access::Read, move |root, _| svg(root, &query)).await?;
    let size = bytes.len() as u64;
    Ok(media::svg_document(Body::from(bytes), size)?)
}

fn svg(root: &Root, query: &FileQuery) -> Result<Vec<u8>, ApiError> {
    require_file(root, &query.path)?;
    let bytes = root.read(&query.path)?;
    if media::content_type(&bytes) != media::SVG_KIND {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            media::NOT_SVG,
        ));
    }
    Ok(bytes)
}

pub(super) async fn write(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<WriteRequest>,
) -> Result<Json<HashReply>, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        require_file(root, &request.path)?;
        if request.contents.len() as u64 > confined::file_limit(&request.path) {
            return Err(confined::too_large(&request.path).into());
        }
        let original = root.read_whole(&request.path)?;
        if hash(&original) != request.expected_hash {
            return Err(ApiError::new(StatusCode::PRECONDITION_FAILED, STALE));
        }
        let expected = str::from_utf8(&original)
            .ok()
            .filter(|_| !binary(&original))
            .ok_or(confined::Error::Binary)?;
        if request.contents.contains('\0') {
            return Err(confined::Error::Binary.into());
        }
        root.write(&request.path, &request.contents, expected)?;
        Ok(Json(HashReply {
            hash: hash(request.contents.as_bytes()),
        }))
    })
    .await
}

/// Writes the request body to `path` as it is, the way [`write`] writes text: over the file whose
/// hash is `expected_hash`, else, without one, as a new file that never replaces an entry there,
/// with any missing folders made. Either way the file appears whole or not at all.
pub(super) async fn write_bytes(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<BytesQuery>,
    body: Bytes,
) -> Result<(StatusCode, Json<HashReply>), ApiError> {
    if body.len() as u64 > confined::file_limit(&query.path) {
        return Err(confined::too_large(&query.path).into());
    }
    run(state, id, Access::Write, move |root, _| {
        if query.path.is_empty() {
            return Err(ApiError::bad(EMPTY_PATH));
        }
        let status = match &query.expected_hash {
            Some(expected) => {
                require_file(root, &query.path)?;
                let original = root.read_whole(&query.path)?;
                if hash(&original) != *expected {
                    return Err(ApiError::new(StatusCode::PRECONDITION_FAILED, STALE));
                }
                root.replace_bytes(&query.path, &body, &original)?;
                StatusCode::OK
            }
            None => {
                root.upload(&query.path, body.as_ref(), false)?;
                StatusCode::CREATED
            }
        };
        Ok((status, Json(HashReply { hash: hash(&body) })))
    })
    .await
}

pub(super) async fn create(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<CreateRequest>,
) -> Result<Response, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        if request.directory && request.contents.is_some() {
            return Err(ApiError::bad(DIRECTORY_CONTENTS));
        }
        if request.parents {
            root.create_parents(&request.path)?;
        }
        let Some(contents) = request.contents else {
            root.create(&request.path, request.directory)?;
            return Ok(StatusCode::CREATED.into_response());
        };
        root.create_file(&request.path, &contents)?;
        let reply = HashReply {
            hash: hash(contents.as_bytes()),
        };
        Ok((StatusCode::CREATED, Json(reply)).into_response())
    })
    .await
}

pub(super) async fn rename(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<TransferRequest>,
) -> Result<StatusCode, ApiError> {
    transfer(state, id, request, Root::rename).await
}

pub(super) async fn copy(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<TransferRequest>,
) -> Result<StatusCode, ApiError> {
    transfer(state, id, request, Root::copy).await
}

/// Renames or copies an entry with its notes. The notes on a file it replaces go with that file.
async fn transfer(
    state: Arc<NodeState>,
    id: String,
    TransferRequest { from, to, replace }: TransferRequest,
    act: fn(&Root, &str, &str, bool) -> Result<(), confined::Error>,
) -> Result<StatusCode, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        let noted = has_sidecar(root, &from);
        let replaces_notes = replace && has_sidecar(root, &to);
        act(root, &from, &to, replace)?;
        if noted {
            follow_sidecar(
                act(root, &sidecar(&from), &sidecar(&to), replaces_notes),
                &from,
            );
        } else if replaces_notes {
            follow_sidecar(root.delete(&sidecar(&to)), &to);
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// The file beside `path` where the web workbench keeps its notes on it.
fn sidecar(path: &str) -> String {
    format!("{path}{SIDECAR_SUFFIX}")
}

/// Whether `path` and the notes beside it are both regular files, neither a folder nor a link,
/// which is when the notes follow the file as it moves or goes.
fn has_sidecar(root: &Root, path: &str) -> bool {
    regular_file(root, path) && regular_file(root, &sidecar(path))
}

fn regular_file(root: &Root, path: &str) -> bool {
    root.entry_path(path)
        .is_ok_and(|entry| fs::symlink_metadata(entry).is_ok_and(|metadata| metadata.is_file()))
}

/// Logs a sidecar that could not follow its file. The file itself already
/// moved or went, so the request still succeeds.
fn follow_sidecar(result: Result<(), confined::Error>, path: &str) {
    match result {
        Ok(()) => {}
        Err(confined::Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!(path, %error, "the notes beside a file did not follow it"),
    }
}

pub(super) async fn delete(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<FileQuery>,
) -> Result<StatusCode, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        if request.path.is_empty() {
            return Err(ApiError::bad(EMPTY_PATH));
        }
        root.entry_path(&request.path)?;
        let noted = has_sidecar(root, &request.path);
        root.delete_tree(&request.path)?;
        if noted {
            follow_sidecar(root.delete(&sidecar(&request.path)), &request.path);
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

pub(super) async fn quick_open(
    State(state): State<Arc<NodeState>>,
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

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::content_type;

    const OCTETS: &str = "application/octet-stream";
    const TEXT: &str = "text/plain; charset=utf-8";

    #[test_case(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", "image/png"; "png")]
    #[test_case(b"\xff\xd8\xff\xe0\0\x10JFIF", "image/jpeg"; "jpeg")]
    #[test_case(b"GIF89a\x01\0\x01\0", "image/gif"; "gif")]
    #[test_case(b"RIFF\x24\0\0\0WEBPVP8 ", "image/webp"; "webp")]
    #[test_case(b"\0\0\0\x1cftypavif\0\0\0\0avifmif1", "image/avif"; "avif")]
    #[test_case(b"\0\0\0\x1cftypavis\0\0\0\0avismif1", "image/avif"; "avif_sequence")]
    #[test_case(b"BM\x46\0\0\0\0\0\0\0\x36\0\0\0\x28\0", "image/bmp"; "bmp")]
    #[test_case(b"%PDF-1.7\n", "application/pdf"; "pdf")]
    #[test_case(b"RIFF\x24\0\0\0WAVEfmt ", OCTETS; "riff_wave_is_no_image")]
    #[test_case(b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom", OCTETS; "other_ftyp_brand_is_no_image")]
    #[test_case(b"BMW owners' manual\n", TEXT; "text_starting_bm_is_no_image")]
    #[test_case(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", TEXT; "svg_stays_text")]
    fn read_types_files_by_their_header(bytes: &[u8], expected: &str) {
        assert_eq!(content_type(bytes), expected);
    }
}
