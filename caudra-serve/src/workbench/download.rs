//! Downloads of a worktree's files as they are, and of its folders as zip
//! archives written while they stream.

use std::fs::{File, Metadata};
use std::io::{self, BufWriter, ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_files::fs::confined::{self, Root, WalkedKind};
use futures_util::stream;
use http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderValue, StatusCode};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

use super::files::FileQuery;
use super::{Access, ApiError, DOWNLOAD_PATH, file_scope, run};
use crate::auth::Principal;
use crate::link::{Selection, spawn_blocking};
use crate::media::{self, PLAYBACK_CACHE, PlayTicketReply, TicketQuery};
use crate::node::NodeState;
use crate::routes::{NO_SNIFF, attachment};

const CHUNK_BYTES: usize = 64 * 1024;
const CHUNKS_IN_FLIGHT: usize = 4;
const OCTET_STREAM: &str = "application/octet-stream";
const ZIP_TYPE: &str = "application/zip";
const ZIP_EXTENSION: &str = ".zip";
const SANDBOX: &str = "sandbox; default-src 'none'";
const FOLDER_SEPARATOR: char = '/';
/// The name of a download whose path names none, such as the root folder.
const UNNAMED: &str = "download";
const SIGNED_OUT: &str = "the device that asked for this download signed out";

/// What a download sends: a file opened before the reply, or a folder
/// walked while the reply streams.
enum Download {
    File {
        file: File,
        size: u64,
        name: String,
    },
    Folder {
        root: Root,
        path: String,
        include_ignored: bool,
        name: String,
    },
}

/// A ticket that downloads the file or folder `path` names, which a link
/// sends without a bearer token.
pub(super) async fn ticket(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    Json(request): Json<FileQuery>,
) -> Result<Json<PlayTicketReply>, ApiError> {
    let scope = file_scope(
        &state.frame_prefix,
        DOWNLOAD_PATH,
        &id,
        &request.path,
        request.include_ignored,
    );
    run(Arc::clone(&state), id, Access::Read, move |root, _| {
        opened(root, &request).map(drop)
    })
    .await?;
    Ok(Json(media::play_ticket_reply(
        &state.auth,
        scope,
        holder,
        selection.instance.as_deref(),
    )?))
}

/// The file `path` names as an attachment, or the folder as a zip archive
/// of what the tree shows, until the ticket's device signs out.
pub(super) async fn download(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    Query(ticket): Query<TicketQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let scope = file_scope(
        &state.frame_prefix,
        DOWNLOAD_PATH,
        &id,
        &query.path,
        query.include_ignored,
    );
    let closed = state
        .auth
        .admit_playback_ticket(ticket.ticket(), &scope, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let (mut response, name) =
        match run(state, id, Access::Read, move |root, _| opened(root, &query)).await? {
            Download::File { file, size, name } => {
                let mut response =
                    media::ranged(file, size, None, &headers, closed.cancelled_owned()).await?;
                response
                    .headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static(OCTET_STREAM));
                (response, name)
            }
            Download::Folder {
                root,
                path,
                include_ignored,
                name,
            } => {
                let body = archive(root, path, include_ignored, name.clone(), closed);
                let mut response = body.into_response();
                response
                    .headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static(ZIP_TYPE));
                (response, format!("{name}{ZIP_EXTENSION}"))
            }
        };
    let sent = response.headers_mut();
    sent.insert(
        CONTENT_DISPOSITION,
        attachment(&name)
            .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?,
    );
    sent.insert(CACHE_CONTROL, HeaderValue::from_static(PLAYBACK_CACHE));
    sent.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static(NO_SNIFF));
    sent.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(SANDBOX));
    Ok(response)
}

/// The file `query` names, opened, or the folder, ready to walk. The whole
/// worktree is the folder named after its root.
fn opened(root: &Root, query: &FileQuery) -> Result<Download, ApiError> {
    let resolved = root.resolve(&query.path, query.include_ignored)?;
    let name = resolved.file_name().map_or_else(
        || UNNAMED.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    if resolved.is_dir() {
        return Ok(Download::Folder {
            root: Root::new(root.path())?,
            path: query.path.clone(),
            include_ignored: query.include_ignored,
            name,
        });
    }
    let file = root.open(&query.path)?;
    let size = file.metadata().map_err(confined::Error::from)?.len();
    Ok(Download::File { file, size, name })
}

/// The zip archive of the folder `path`, as a body written on a blocking
/// thread a few chunks ahead of the client. An error ends the body early, so
/// the browser reports a failed download rather than saving a cut archive.
fn archive(
    root: Root,
    path: String,
    include_ignored: bool,
    name: String,
    closed: CancellationToken,
) -> Body {
    let (sender, receiver) = mpsc::channel(CHUNKS_IN_FLIGHT);
    let failed = sender.clone();
    spawn_blocking(move || {
        let chunks = Chunks { sender, closed };
        let Err(error) = write_archive(&root, &path, include_ignored, &name, chunks) else {
            return;
        };
        if error.kind() != ErrorKind::BrokenPipe {
            tracing::warn!(path, %error, "a folder download stopped before its archive was complete");
        }
        failed.blocking_send(Err(error)).ok();
    });
    Body::from_stream(stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    }))
}

fn write_archive(
    root: &Root,
    path: &str,
    include_ignored: bool,
    name: &str,
    chunks: Chunks,
) -> io::Result<()> {
    let mut zip = ZipWriter::new_stream(BufWriter::with_capacity(CHUNK_BYTES, chunks));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.add_directory(name, options)?;
    for entry in root.walk(path, include_ignored).map_err(io::Error::other)? {
        let entry = entry.map_err(io::Error::other)?;
        let archived = format!("{name}{FOLDER_SEPARATOR}{}", entry.path);
        let inside = match path.is_empty() {
            true => entry.path,
            false => format!("{path}{FOLDER_SEPARATOR}{}", entry.path),
        };
        match entry.kind {
            WalkedKind::Directory => zip.add_directory(archived, options)?,
            WalkedKind::Symlink => {
                let target = root.read_link(&inside).map_err(io::Error::other)?;
                zip.add_symlink(archived, String::from_utf8_lossy(&target), options)?;
            }
            WalkedKind::File => {
                let mut file = root.open(&inside).map_err(io::Error::other)?;
                zip.start_file(archived, file_options(options, &file.metadata()?))?;
                io::copy(&mut file, &mut zip)?;
            }
        }
    }
    zip.finish()?.flush()
}

/// `options` with the size, time and mode of the file `metadata` describes.
fn file_options(options: SimpleFileOptions, metadata: &Metadata) -> SimpleFileOptions {
    let options = options.large_file(metadata.len() >= u64::from(u32::MAX));
    #[cfg(unix)]
    let options = options.unix_permissions(metadata.permissions().mode());
    match modified(metadata) {
        Some(time) => options.last_modified_time(time),
        None => options,
    }
}

/// When the file `metadata` describes last changed, in local time, as a zip
/// entry records it.
fn modified(metadata: &Metadata) -> Option<DateTime> {
    let local = Timestamp::try_from(metadata.modified().ok()?)
        .ok()?
        .to_zoned(TimeZone::system());
    DateTime::from_date_and_time(
        u16::try_from(local.year()).ok()?,
        u8::try_from(local.month()).ok()?,
        u8::try_from(local.day()).ok()?,
        u8::try_from(local.hour()).ok()?,
        u8::try_from(local.minute()).ok()?,
        u8::try_from(local.second()).ok()?,
    )
    .ok()
}

/// Sends what an archive writes to the body in chunks, waiting while the
/// client is behind, and fails once the client is gone or the device that
/// asked signed out.
struct Chunks {
    sender: mpsc::Sender<io::Result<Bytes>>,
    closed: CancellationToken,
}

impl Write for Chunks {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.closed.is_cancelled() {
            return Err(io::Error::new(ErrorKind::PermissionDenied, SIGNED_OUT));
        }
        self.sender
            .blocking_send(Ok(Bytes::copy_from_slice(bytes)))
            .map_err(|_| io::Error::from(ErrorKind::BrokenPipe))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
