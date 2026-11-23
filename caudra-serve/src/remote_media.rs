//! Images, video and audio that a service's markdown links to, and either
//! side of a file a change request changes, fetched by this server and
//! served to the page under a ticket. The browser never calls the service
//! and never holds its credential, and an `<img>` or `<video>` loads the
//! bytes from this server under `default-src 'self'`.
//!
//! A ticket is the source it opens, with the URL for markdown media, the
//! device that minted it, and the time it expires, sealed by the server
//! secret. It holds no device token. It lasts an hour, unless its device or
//! every device is signed out first.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Read};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_files::fs::confined::MAX_FILE_BYTES;
use caudra_integrations::model::{ChangeRequestRef, RepoRef, Side};
use caudra_integrations::transport::StreamResponse;
use caudra_integrations::{Hub, IntegrationError, Reason};
use futures_util::{StreamExt, stream};
use http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, ETAG, LAST_MODIFIED, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, SemaphorePermit, mpsc};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::auth::{Auth, Principal};
use crate::devices::DeviceId;
use crate::lifetime::{Hold, Lifetime};
use crate::link::spawn_blocking;
use crate::routes::{AppState, FRAME_SANDBOX, NO_SNIFF};

pub(crate) const TICKETS_PATH: &str = "/api/remote-media/tickets";
pub(crate) const MEDIA_PATH: &str = "/remote-media/{ticket}";
const MEDIA_PREFIX: &str = "/remote-media/";
const SEAL_PURPOSE: &str = "remote-media";
const SEAL_SEPARATOR: char = '.';
const TICKET_SECONDS: i64 = 60 * 60;
const MAX_URLS: usize = 50;
const MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
/// How many fetches run at once across the process, each holding a
/// blocking thread and an upstream connection until its body ends.
const MAX_FETCHES: usize = 8;
/// How long a fetch waits for one of [`MAX_FETCHES`] before it is refused,
/// so a page of images queues briefly instead of breaking.
const FETCH_WAIT: Duration = Duration::from_secs(5);
/// Sent with every answer, so media opened as a page runs no script and
/// loads nothing.
const MEDIA_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox";
const CROSS_ORIGIN_RESOURCE_POLICY: HeaderName =
    HeaderName::from_static("cross-origin-resource-policy");
const SAME_ORIGIN: &str = "same-origin";
const PRIVATE_MAX_AGE: &str = "private, max-age=";
const SVG_TYPE: &str = "image/svg+xml";
const IMAGE_TYPE: &str = "image/";
const TYPE_PARAMETERS: char = ';';
const EXTENSION_SEPARATOR: char = '.';
const EXTENSION_TYPES: [(&str, &str); 20] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("svg", SVG_TYPE),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("ogv", "video/ogg"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("oga", "audio/ogg"),
    ("flac", "audio/flac"),
];
/// What a browser's media request may tell the service: the bytes it wants
/// and the copy it already holds.
const FORWARDED: [&str; 4] = ["range", "if-range", "if-none-match", "if-modified-since"];
/// What the service's answer may tell the browser beside the bytes.
const PASSED_BACK: [HeaderName; 4] = [CONTENT_RANGE, ACCEPT_RANGES, ETAG, LAST_MODIFIED];
const CHUNK_BYTES: usize = 64 * 1024;
const CHUNKS_IN_FLIGHT: usize = 4;
const NOT_MODIFIED: u16 = 304;
const SERVER_ERRORS: u16 = 500;
const DELIVERED: [u16; 2] = [200, 206];
/// The most of a changed file read whole: as much as the workbench edits.
const MAX_REVISION_BYTES: usize = MAX_FILE_BYTES as usize;
const OCTET_STREAM: &str = "application/octet-stream";
const PDF: (&str, &str) = ("pdf", "application/pdf");
/// What a changed file streams as rather than whole.
const STREAMED_TYPES: [&str; 2] = ["video/", "audio/"];
const PATH_SEPARATOR: char = '/';
const URL_COUNT: &str = "Ask for tickets for 1 to 50 URLs at a time";
const REVISION_URLS: &str = "A revision ticket names its file and takes no URLs";
const BUSY: &str = "Too much media is loading. Try again in a moment";

static FETCHES: Semaphore = Semaphore::const_new(MAX_FETCHES);
/// What a changed file keeps as its type: the media types but SVG, and
/// PDF. Any other is served as [`OCTET_STREAM`].
static PREVIEW_TYPES: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
    EXTENSION_TYPES
        .into_iter()
        .filter(|(_, kind)| *kind != SVG_TYPE)
        .chain([PDF])
        .collect()
});

/// Where the media a ticket opens came from. A later kind, such as a public
/// page, adds a variant and no route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum MediaSource {
    /// Markdown of `repo` on the service connected for `host`.
    Integration { host: String, repo: String },
    /// The `side` of `path`, a file that change request `number` of `repo`
    /// changes, on the service connected for `host`.
    Revision {
        host: String,
        repo: String,
        number: u64,
        path: String,
        side: Side,
    },
}

#[derive(Deserialize)]
struct TicketRequest {
    source: MediaSource,
    /// What an `integration` source's markdown links to. A `revision` source
    /// names its one file and takes none.
    #[serde(default)]
    urls: Vec<String>,
}

#[derive(Serialize)]
struct TicketReply {
    tickets: BTreeMap<String, Option<String>>,
}

/// The one ticket a `revision` source gets.
#[derive(Serialize)]
struct RevisionTicketReply {
    ticket: String,
}

/// What a ticket carries, sealed.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Sealed {
    source: MediaSource,
    /// The URL an `integration` ticket opens. A `revision` source names its
    /// file itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// The device that minted it, or `None` for the command line.
    device: Option<DeviceId>,
    expires: i64,
}

/// What a fetch answered, ready for the browser.
enum Delivery {
    Whole(Upstream, Vec<u8>),
    /// A body still being read, with the fetch slot it holds until it ends.
    Streamed(Upstream, Box<dyn Read + Send>, SemaphorePermit<'static>),
    NotModified(Vec<(String, String)>),
}

/// How an answer may be served, by the file name its type falls back to.
enum Served {
    /// Media that markdown links to.
    Markdown(String),
    /// Either side of a changed file.
    Revision(String),
}

/// The status, media type and headers of an answer that holds bytes.
struct Upstream {
    status: u16,
    kind: &'static str,
    headers: Vec<(String, String)>,
}

/// The route that mints tickets, behind `/api`'s credential.
pub(crate) fn ticket_routes() -> Router<Arc<AppState>> {
    Router::new().route(TICKETS_PATH, post(tickets))
}

/// The route a ticket alone opens, its replies sandboxed as a node's frame
/// content is, beside the policy of their own.
pub(crate) fn media_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(MEDIA_PATH, get(media))
        .layer(middleware::map_response(sandboxed))
}

async fn sandboxed(mut response: Response) -> Response {
    response.headers_mut().append(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(FRAME_SANDBOX),
    );
    response
}

/// `POST /api/remote-media/tickets`: for an `integration` source, a ticket
/// path for each URL the source's service hosts as media, and `null` for any
/// other, where a host with no connection hosts none. For a `revision`
/// source, the one ticket path that opens its file, which the service
/// checks only once it is opened.
async fn tickets(
    State(state): State<Arc<AppState>>,
    Extension(holder): Extension<Principal>,
    body: Result<Json<TicketRequest>, JsonRejection>,
) -> Response {
    let device = match holder {
        Principal::Cli => None,
        Principal::Device(id) => Some(id),
        Principal::Node(_) => return StatusCode::FORBIDDEN.into_response(),
    };
    let Json(request) = match body {
        Ok(body) => body,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    let (MediaSource::Integration { repo, .. } | MediaSource::Revision { repo, .. }) =
        &request.source;
    let repo = match RepoRef::parse(repo) {
        Ok(repo) => repo,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let MediaSource::Integration { host, .. } = &request.source else {
        return revision_ticket(&state.auth, request, device);
    };
    let host = host.clone();
    if request.urls.is_empty() || request.urls.len() > MAX_URLS {
        return (StatusCode::BAD_REQUEST, URL_COUNT).into_response();
    }
    let parsed: Vec<Option<Url>> = request
        .urls
        .iter()
        .map(|url| Url::parse(url).ok())
        .collect();
    let candidates: Vec<Url> = parsed.iter().flatten().cloned().collect();
    let hub = Arc::clone(&state.integrations);
    let hosted = match spawn_blocking(move || hub.hosts_media(&host, &repo, &candidates)).await {
        Ok(Ok(hosted)) => hosted,
        Ok(Err(error)) if matches!(error.reason(), Reason::NotConnected | Reason::Unsupported) => {
            Vec::new()
        }
        Ok(Err(error)) => return refusal(&error).into_response(),
        Err(error) => {
            tracing::error!(%error, "remote media task failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let expires = Timestamp::now().as_second() + TICKET_SECONDS;
    let mut hosted = hosted.into_iter();
    let tickets = request
        .urls
        .into_iter()
        .zip(parsed)
        .map(|(asked, url)| {
            let ticket = url
                .filter(|_| hosted.next().unwrap_or_default())
                .and_then(|url| {
                    let sealed = Sealed {
                        source: request.source.clone(),
                        url: Some(url.into()),
                        device: device.clone(),
                        expires,
                    };
                    Some(format!("{MEDIA_PREFIX}{}", mint(&state.auth, &sealed)?))
                });
            (asked, ticket)
        })
        .collect();
    Json(TicketReply { tickets }).into_response()
}

/// The ticket path that opens the file a `revision` source names.
fn revision_ticket(auth: &Auth, request: TicketRequest, device: Option<DeviceId>) -> Response {
    if !request.urls.is_empty() {
        return (StatusCode::BAD_REQUEST, REVISION_URLS).into_response();
    }
    let sealed = Sealed {
        source: request.source,
        url: None,
        device,
        expires: Timestamp::now().as_second() + TICKET_SECONDS,
    };
    match mint(auth, &sealed) {
        Some(ticket) => Json(RevisionTicketReply {
            ticket: format!("{MEDIA_PREFIX}{ticket}"),
        })
        .into_response(),
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `GET /remote-media/{ticket}`: the media a fresh ticket opens, fetched
/// with the browser's range and revalidation headers. It holds the
/// connection open until its body ends, so a video plays past the
/// connection's own lifetime.
async fn media(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path(ticket): Path<String>,
    headers: HeaderMap,
) -> Response {
    let now = Timestamp::now().as_second();
    let Some((sealed, signed_out)) = admit(&state.auth, &ticket, now) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let held = lifetime.hold_open();
    let Some(slot) = fetch_slot(&FETCHES, FETCH_WAIT).await else {
        tracing::debug!(max = MAX_FETCHES, "remote media refused while busy");
        return (StatusCode::SERVICE_UNAVAILABLE, BUSY).into_response();
    };
    let seconds_left = sealed.expires - now;
    let forwarded: Vec<(&'static str, String)> = FORWARDED
        .into_iter()
        .filter_map(|name| Some((name, headers.get(name)?.to_str().ok()?.to_owned())))
        .collect();
    let hub = Arc::clone(&state.integrations);
    let gone = signed_out.child_token();
    let _cancel_when_gone = gone.clone().drop_guard();
    match spawn_blocking(move || deliver(&hub, sealed, &forwarded, slot, &gone)).await {
        Ok(Ok(delivery)) => respond(delivery, seconds_left, held, signed_out),
        Ok(Err(status)) => status.into_response(),
        Err(error) => {
            tracing::error!(%error, "remote media task failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn mint(auth: &Auth, sealed: &Sealed) -> Option<String> {
    let payload = serde_json::to_vec(sealed).ok()?;
    let seal = auth.seal(SEAL_PURPOSE, &payload);
    Some(format!(
        "{}{SEAL_SEPARATOR}{}",
        URL_SAFE_NO_PAD.encode(&payload),
        URL_SAFE_NO_PAD.encode(seal)
    ))
}

/// What `ticket` opens, if this server sealed it and it has not expired by
/// `now`, in seconds.
fn open(auth: &Auth, ticket: &str, now: i64) -> Option<Sealed> {
    let (payload, seal) = ticket.split_once(SEAL_SEPARATOR)?;
    let payload = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let seal = URL_SAFE_NO_PAD.decode(seal).ok()?;
    if !auth.opens(SEAL_PURPOSE, &payload, &seal) {
        return None;
    }
    serde_json::from_slice::<Sealed>(&payload)
        .ok()
        .filter(|sealed| now < sealed.expires)
}

/// What a fresh `ticket` opens while the device that minted it is still
/// signed in, with what cancels once it signs out.
fn admit(auth: &Auth, ticket: &str, now: i64) -> Option<(Sealed, CancellationToken)> {
    let sealed = open(auth, ticket, now)?;
    let minter = sealed
        .device
        .clone()
        .map_or(Principal::Cli, Principal::Device);
    let signed_out = auth.closer(&minter)?;
    Some((sealed, signed_out))
}

/// One of `fetches`' slots, waiting no longer than `wait` for one to free.
async fn fetch_slot(fetches: &Semaphore, wait: Duration) -> Option<SemaphorePermit<'_>> {
    timeout(wait, fetches.acquire()).await.ok()?.ok()
}

/// Fetches what `sealed` names and decides what the browser gets. Markdown
/// media is refused unless the service answered image, video or audio
/// bytes, and an image comes only whole and no larger than
/// [`MAX_IMAGE_BYTES`]. A changed file may be any bytes: one of
/// [`PREVIEW_TYPES`] keeps its type and any other, an SVG too, is
/// [`OCTET_STREAM`], and all but video and audio come only whole and no
/// larger than [`MAX_REVISION_BYTES`]. `slot` is freed once the service's
/// body is read, and the read stops once the browser is `gone`.
fn deliver(
    hub: &Hub,
    sealed: Sealed,
    forwarded: &[(&'static str, String)],
    slot: SemaphorePermit<'static>,
    gone: &CancellationToken,
) -> Result<Delivery, StatusCode> {
    let (answer, served) = fetch_source(hub, sealed, forwarded)?;
    if answer.status >= SERVER_ERRORS {
        tracing::debug!(status = answer.status, "remote media service failed");
        return Err(StatusCode::BAD_GATEWAY);
    }
    if answer.status == NOT_MODIFIED {
        return Ok(Delivery::NotModified(answer.headers));
    }
    if !DELIVERED.contains(&answer.status) {
        tracing::debug!(status = answer.status, "remote media service refused");
        return Err(StatusCode::NOT_FOUND);
    }
    let (kind, whole) = match served {
        Served::Markdown(name) => {
            let kind = media_type(&answer, &name, &EXTENSION_TYPES)
                .ok_or(StatusCode::UNSUPPORTED_MEDIA_TYPE)?;
            (
                kind,
                kind.starts_with(IMAGE_TYPE).then_some(MAX_IMAGE_BYTES),
            )
        }
        Served::Revision(name) => {
            let kind = media_type(&answer, &name, &PREVIEW_TYPES).unwrap_or(OCTET_STREAM);
            let streamed = STREAMED_TYPES.iter().any(|prefix| kind.starts_with(prefix));
            (kind, (!streamed).then_some(MAX_REVISION_BYTES))
        }
    };
    let StreamResponse {
        status,
        headers,
        body,
    } = answer;
    let upstream = Upstream {
        status,
        kind,
        headers,
    };
    let Some(cap) = whole else {
        return Ok(Delivery::Streamed(upstream, body, slot));
    };
    let declared = header(&upstream.headers, CONTENT_LENGTH.as_str())
        .and_then(|length| length.parse::<usize>().ok());
    if declared.is_some_and(|length| length > cap) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let bytes = read_whole(body, cap, gone)?;
    Ok(Delivery::Whole(upstream, bytes))
}

/// What the source of `sealed` answered, with how it may be served.
fn fetch_source(
    hub: &Hub,
    sealed: Sealed,
    forwarded: &[(&'static str, String)],
) -> Result<(StreamResponse, Served), StatusCode> {
    let (answer, served) = match sealed.source {
        MediaSource::Integration { host, repo } => {
            let repo = RepoRef::parse(&repo).map_err(|_| StatusCode::NOT_FOUND)?;
            let url = sealed
                .url
                .and_then(|url| Url::parse(&url).ok())
                .ok_or(StatusCode::NOT_FOUND)?;
            let name = url
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .unwrap_or_default()
                .to_owned();
            (
                hub.media(&host, &repo, &url, forwarded),
                Served::Markdown(name),
            )
        }
        MediaSource::Revision {
            host,
            repo,
            number,
            path,
            side,
        } => {
            let change = ChangeRequestRef {
                repo: RepoRef::parse(&repo).map_err(|_| StatusCode::NOT_FOUND)?,
                number,
            };
            let name = path
                .rsplit(PATH_SEPARATOR)
                .next()
                .unwrap_or_default()
                .to_owned();
            (
                hub.revision_media(&host, &change, &path, side, forwarded),
                Served::Revision(name),
            )
        }
    };
    match answer {
        Ok(Some(answer)) => Ok((answer, served)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(error) => Err(refusal(&error)),
    }
}

/// All of `body`, read a chunk at a time, refused once it passes `cap` bytes
/// and dropped once the browser is `gone`.
fn read_whole(
    mut body: Box<dyn Read + Send>,
    cap: usize,
    gone: &CancellationToken,
) -> Result<Vec<u8>, StatusCode> {
    let mut bytes = Vec::new();
    loop {
        if gone.is_cancelled() {
            return Err(StatusCode::NOT_FOUND);
        }
        let Some(chunk) = next_chunk(&mut body).map_err(|_| StatusCode::BAD_GATEWAY)? else {
            return Ok(bytes);
        };
        if bytes.len() + chunk.len() > cap {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
    }
}

/// The next chunk of `body`, or `None` at its end.
fn next_chunk(body: &mut dyn Read) -> io::Result<Option<Bytes>> {
    let mut chunk = vec![0; CHUNK_BYTES];
    loop {
        match body.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(read) => {
                chunk.truncate(read);
                return Ok(Some(Bytes::from(chunk)));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The media type the service declared when its essence is exactly one of
/// `types`, else the one `name`'s extension names there. Never the
/// service's own text, which could name a type a browser renders as a page.
fn media_type(
    answer: &StreamResponse,
    name: &str,
    types: &[(&str, &'static str)],
) -> Option<&'static str> {
    let served = |essence: &str| {
        types
            .iter()
            .map(|(_, kind)| *kind)
            .find(|kind| *kind == essence)
    };
    answer
        .header(CONTENT_TYPE.as_str())
        .and_then(|declared| {
            let essence = declared.split(TYPE_PARAMETERS).next()?;
            served(&essence.trim().to_ascii_lowercase())
        })
        .or_else(|| {
            let (_, extension) = name.rsplit_once(EXTENSION_SEPARATOR)?;
            types
                .iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(extension))
                .map(|(_, kind)| *kind)
        })
}

fn respond(
    delivery: Delivery,
    seconds_left: i64,
    held: Hold,
    signed_out: CancellationToken,
) -> Response {
    let (status, kind, headers, length, body) = match delivery {
        Delivery::Whole(upstream, bytes) => (
            upstream.status,
            Some(upstream.kind),
            upstream.headers,
            Some(bytes.len().to_string()),
            Body::from(bytes),
        ),
        Delivery::Streamed(upstream, body, slot) => {
            let length = header(&upstream.headers, CONTENT_LENGTH.as_str()).map(str::to_owned);
            (
                upstream.status,
                Some(upstream.kind),
                upstream.headers,
                length,
                streamed(body, slot, signed_out),
            )
        }
        Delivery::NotModified(headers) => (NOT_MODIFIED, None, headers, None, Body::empty()),
    };
    let mut response = Response::new(holding_open(body, held));
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let sent = response.headers_mut();
    for name in PASSED_BACK {
        if let Some(value) =
            header(&headers, name.as_str()).and_then(|value| HeaderValue::from_str(value).ok())
        {
            sent.insert(name, value);
        }
    }
    if let Some(length) = length.and_then(|length| HeaderValue::from_str(&length).ok()) {
        sent.insert(CONTENT_LENGTH, length);
    }
    if let Some(kind) = kind {
        sent.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    }
    sent.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(MEDIA_CSP));
    sent.insert(
        CROSS_ORIGIN_RESOURCE_POLICY,
        HeaderValue::from_static(SAME_ORIGIN),
    );
    sent.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static(NO_SNIFF));
    if let Ok(cache) = HeaderValue::from_str(&format!("{PRIVATE_MAX_AGE}{seconds_left}")) {
        sent.insert(CACHE_CONTROL, cache);
    }
    response
}

/// `body`, keeping its connection open past the connection's own lifetime
/// until it is sent or dropped.
fn holding_open(body: Body, held: Hold) -> Body {
    Body::from_stream(body.into_data_stream().map(move |chunk| {
        let _held = &held;
        chunk
    }))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// A body read off the runtime as the browser takes it, a few chunks ahead.
/// The read stops, freeing `slot`, once the browser is gone or the device
/// that minted the ticket is `signed_out`, which cuts the body short.
fn streamed(
    mut body: Box<dyn Read + Send>,
    slot: SemaphorePermit<'static>,
    signed_out: CancellationToken,
) -> Body {
    let (chunks, arriving) = mpsc::channel::<io::Result<Bytes>>(CHUNKS_IN_FLIGHT);
    spawn_blocking(move || {
        let _slot = slot;
        while !chunks.is_closed() {
            if signed_out.is_cancelled() {
                let _ = chunks.blocking_send(Err(ErrorKind::ConnectionAborted.into()));
                return;
            }
            let Some(chunk) = next_chunk(&mut body).transpose() else {
                return;
            };
            let failed = chunk.is_err();
            if chunks.blocking_send(chunk).is_err() || failed {
                return;
            }
        }
    });
    Body::from_stream(stream::unfold(arriving, |mut arriving| async move {
        arriving.recv().await.map(|chunk| (chunk, arriving))
    }))
}

/// What the browser gets when the hub could not fetch: the reason only,
/// never the service's words, which may hold a signed URL.
fn refusal(error: &IntegrationError) -> StatusCode {
    tracing::debug!(reason = ?error.reason(), "remote media not fetched");
    match error {
        IntegrationError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => match error.reason() {
            Reason::Unreachable | Reason::Failed | Reason::RateLimited => StatusCode::BAD_GATEWAY,
            _ => StatusCode::NOT_FOUND,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    #[cfg(debug_assertions)]
    use std::path::Path as FilePath;
    use std::sync::Mutex;

    #[cfg(debug_assertions)]
    use caudra_integrations::fixture::Fixtures;
    use caudra_integrations::transport::{Request, Response as Answer, Transport, TransportError};
    use http::Method;
    use http::header::RANGE;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::auth::{SHA256_BYTES, Secret};
    use crate::devices::Devices;
    use crate::instance::SERVE_DIRECTORY;
    use crate::integrations::CONNECTIONS_PATH;
    #[cfg(debug_assertions)]
    use crate::integrations::ISSUES_PATH;
    use crate::test_server::{Reply, TestServer};

    const HOST: &str = "github.com";
    const REPO: &str = "octo/hello";
    const OTHER_REPO: &str = "octo/other";
    const TOKEN: &str = "ghp_canary4711";
    const USER_URL: &str = "https://api.github.com/user";
    const IMAGE: &str = "https://github.com/user-attachments/assets/0b5c1e3a-0001";
    const SVG: &str = "https://github.com/user-attachments/assets/0b5c1e3a-0002";
    const VIDEO: &str = "https://github.com/user-attachments/assets/0b5c1e3a-0003";
    const RAW_PNG: &str = "https://raw.githubusercontent.com/octo/hello/main/shot.png";
    const RAW_TEXT: &str = "https://raw.githubusercontent.com/octo/hello/main/notes";
    const FAILING: &str = "https://github.com/user-attachments/assets/0b5c1e3a-0005";
    const UNREACHABLE: &str = "https://github.com/user-attachments/assets/0b5c1e3a-0006";
    const PAGE: &str = "https://github.com/octo/hello/issues/3";
    const IMAGE_BYTES: &str = "png-bytes";
    const VIDEO_PART: &str = "video-part";
    const PNG_TYPE: &str = "image/png";
    const WEBM_TYPE: &str = "video/webm";
    const OCTET_TYPE: &str = "application/octet-stream";
    const TEXT_TYPE: &str = "text/plain";
    const FIRST_BYTES: &str = "bytes=0-9";
    const PART_RANGE: &str = "bytes 0-9/100";
    const ETAG_VALUE: &str = "\"v1\"";
    const IF_NONE_MATCH: &str = "if-none-match";
    const OK: u16 = 200;
    const PARTIAL: u16 = 206;
    const SERVER_ERROR: u16 = 503;
    const UNREACHED: &str = "the service did not answer";
    const MINUTE: i64 = 60;
    const NUMBER: u64 = 7;
    const HEAD: &str = "headsha";
    const BASE: &str = "basesha";
    const PULL_NODE: &str = "PR_node7";
    const PULL: &str = "https://api.github.com/repos/octo/hello/pulls/7";
    const PULL_FILES: &str =
        "https://api.github.com/repos/octo/hello/pulls/7/files?per_page=100&page=1";
    const CONTENTS: &str = "https://api.github.com/repos/octo/hello/contents";
    const LOGO: &str = "assets/logo.png";
    const DRAWING: &str = "assets/logo.svg";
    const TOOL: &str = "bin/tool";
    const SPEC: &str = "docs/spec.pdf";
    const CLIP: &str = "media/clip.webm";
    const PDF_TYPE: &str = "application/pdf";
    const GITHUB_RAW_TYPE: &str = "application/vnd.github.raw";
    const MODIFIED: &str = "modified";
    const ADDED: &str = "added";

    #[derive(Default)]
    struct Service {
        answers: Mutex<HashMap<String, Answer>>,
        forwarded: Mutex<Vec<Vec<(&'static str, String)>>>,
    }

    impl Service {
        fn answer(&self, url: &str, status: u16, headers: &[(&str, &str)], body: Vec<u8>) {
            let answer = Answer {
                status,
                headers: headers
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
                body,
            };
            self.answers.lock().unwrap().insert(url.to_owned(), answer);
        }
    }

    impl Transport for Service {
        fn send(&self, request: &Request) -> Result<Answer, TransportError> {
            self.forwarded
                .lock()
                .unwrap()
                .push(request.forwarded.clone());
            if request.url.as_str() == UNREACHABLE {
                return Err(TransportError::Unreachable(UNREACHED.to_owned()));
            }
            Ok(self
                .answers
                .lock()
                .unwrap()
                .get(request.url.as_str())
                .cloned()
                .unwrap_or(Answer {
                    status: 404,
                    headers: Vec::new(),
                    body: Vec::new(),
                }))
        }
    }

    fn fresh_auth() -> (TempDir, Auth) {
        let dir = TempDir::new().unwrap();
        let devices = Devices::load(
            &dir.path().join(SERVE_DIRECTORY),
            CancellationToken::new(),
            Timestamp::now(),
        )
        .unwrap();
        (dir, Auth::new(Secret::generate().unwrap(), devices))
    }

    fn sealed(repo: &str, url: &str, expires: i64) -> Sealed {
        Sealed {
            source: MediaSource::Integration {
                host: HOST.to_owned(),
                repo: repo.to_owned(),
            },
            url: Some(url.to_owned()),
            device: None,
            expires,
        }
    }

    fn revision_source(path: &str, side: Side) -> MediaSource {
        MediaSource::Revision {
            host: HOST.to_owned(),
            repo: REPO.to_owned(),
            number: NUMBER,
            path: path.to_owned(),
            side,
        }
    }

    /// A pull request that changes `path` as `status`.
    fn changes(service: &Service, path: &str, status: &str) {
        let file = json!([{
            "filename": path, "previous_filename": null, "status": status,
            "additions": 0, "deletions": 0, "changes": 0, "patch": null,
        }]);
        let pull =
            json!({ "node_id": PULL_NODE, "head": { "sha": HEAD }, "base": { "sha": BASE } });
        service.answer(PULL_FILES, OK, &[], file.to_string().into_bytes());
        service.answer(PULL, OK, &[], pull.to_string().into_bytes());
    }

    fn head_contents(path: &str) -> String {
        format!("{CONTENTS}/{path}?ref={HEAD}")
    }

    fn ask_revision(
        server: &TestServer,
        token: &str,
        source: &MediaSource,
        urls: &[&str],
    ) -> Reply {
        server.send(Method::POST, TICKETS_PATH, |request| {
            request
                .bearer_auth(token)
                .json(&json!({ "source": source, "urls": urls }))
        })
    }

    fn fetch_revision(
        server: &TestServer,
        token: &str,
        path: &str,
        side: Side,
        range: Option<&str>,
    ) -> Reply {
        let reply = ask_revision(server, token, &revision_source(path, side), &[]);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let ticket = serde_json::from_str::<Value>(&reply.body).unwrap()["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        server.send(Method::GET, &ticket, |request| match range {
            Some(range) => request.header(RANGE, range),
            None => request,
        })
    }

    fn start(service: &Arc<Service>) -> (TestServer, String) {
        service.answer(
            USER_URL,
            OK,
            &[],
            json!({ "login": "octo", "name": null, "html_url": null })
                .to_string()
                .into_bytes(),
        );
        let server = TestServer::start_with_integrations(Arc::clone(service) as Arc<dyn Transport>);
        let token = server.device_token();
        let connected = connect(&server, &token);
        assert_eq!(connected.status, StatusCode::CREATED, "{}", connected.body);
        (server, token)
    }

    fn connect(server: &TestServer, token: &str) -> Reply {
        server.send(Method::POST, CONNECTIONS_PATH, |request| {
            request.bearer_auth(token).json(&json!({
                "integration": "github", "host": HOST, "source": "token",
                "fields": { "token": TOKEN },
            }))
        })
    }

    fn ask(server: &TestServer, token: &str, host: &str, urls: &[&str]) -> Reply {
        server.send(Method::POST, TICKETS_PATH, |request| {
            request.bearer_auth(token).json(&json!({
                "source": { "kind": "integration", "host": host, "repo": REPO },
                "urls": urls,
            }))
        })
    }

    fn tickets(server: &TestServer, token: &str, urls: &[&str]) -> Value {
        let reply = ask(server, token, HOST, urls);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str::<Value>(&reply.body).unwrap()["tickets"].clone()
    }

    fn fetch(server: &TestServer, token: &str, url: &str, range: Option<&str>) -> Reply {
        let path = tickets(server, token, &[url])[url]
            .as_str()
            .unwrap()
            .to_owned();
        server.send(Method::GET, &path, |request| match range {
            Some(range) => request.header(RANGE, range),
            None => request,
        })
    }

    fn sent_header(reply: &Reply, name: HeaderName) -> Option<&str> {
        reply
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
    }

    #[test]
    fn a_ticket_opens_what_it_was_minted_for_until_it_expires() {
        let (_dir, auth) = fresh_auth();
        let now = Timestamp::now().as_second();
        let minted = sealed(REPO, IMAGE, now + TICKET_SECONDS);
        let ticket = mint(&auth, &minted).unwrap();

        assert_eq!(open(&auth, &ticket, now), Some(minted));
        assert_eq!(open(&auth, &ticket, now + TICKET_SECONDS), None);
    }

    #[test_case(sealed(OTHER_REPO, IMAGE, i64::MAX); "another_source")]
    #[test_case(sealed(REPO, SVG, i64::MAX); "another_url")]
    #[test_case(sealed(REPO, IMAGE, i64::MAX - 1); "a_later_expiry")]
    fn a_ticket_never_opens_what_it_was_not_minted_for(forged: Sealed) {
        let (_dir, auth) = fresh_auth();
        let ticket = mint(
            &auth,
            &sealed(REPO, IMAGE, Timestamp::now().as_second() + MINUTE),
        )
        .unwrap();
        let (_, seal) = ticket.split_once(SEAL_SEPARATOR).unwrap();
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged).unwrap());

        let reused = format!("{payload}{SEAL_SEPARATOR}{seal}");

        assert_eq!(open(&auth, &reused, Timestamp::now().as_second()), None);
    }

    #[test]
    fn another_server_cannot_mint_a_ticket() {
        let (_dir, auth) = fresh_auth();
        let (_other_dir, other) = fresh_auth();
        let now = Timestamp::now().as_second();

        let ticket = mint(&other, &sealed(REPO, IMAGE, now + MINUTE)).unwrap();

        assert_eq!(open(&auth, &ticket, now), None);
    }

    #[test]
    fn signing_every_device_out_voids_every_ticket() {
        let (_dir, auth) = fresh_auth();
        let now = Timestamp::now().as_second();
        let ticket = mint(&auth, &sealed(REPO, IMAGE, now + MINUTE)).unwrap();

        auth.sign_out_all().unwrap();

        assert_eq!(open(&auth, &ticket, now), None);
    }

    #[test]
    fn signing_a_device_out_voids_only_its_tickets() {
        let (_dir, auth) = fresh_auth();
        let now = Timestamp::now().as_second();
        let devices = auth.devices();
        let [leaving, staying] = [[1; SHA256_BYTES], [2; SHA256_BYTES]].map(|fingerprint| {
            devices
                .add(fingerprint, String::new(), Timestamp::now())
                .unwrap()
        });
        let minted_by = |device: &DeviceId| {
            mint(
                &auth,
                &Sealed {
                    device: Some(device.clone()),
                    ..sealed(REPO, IMAGE, now + MINUTE)
                },
            )
            .unwrap()
        };
        let (left, stayed) = (minted_by(&leaving), minted_by(&staying));

        assert!(devices.sign_out(&leaving).unwrap());

        assert!(admit(&auth, &left, now).is_none());
        assert!(admit(&auth, &stayed, now).is_some());
    }

    #[tokio::test]
    async fn fetches_past_the_limit_are_refused() {
        let fetches = Semaphore::new(MAX_FETCHES);
        let mut running = Vec::new();
        for _ in 0..MAX_FETCHES {
            running.push(fetch_slot(&fetches, Duration::ZERO).await.unwrap());
        }

        assert!(fetch_slot(&fetches, Duration::ZERO).await.is_none());
        running.pop();
        assert!(fetch_slot(&fetches, Duration::ZERO).await.is_some());
    }

    #[test]
    fn tickets_name_only_media_the_service_hosts() {
        let service = Arc::new(Service::default());
        let (server, token) = start(&service);
        let unparsable = "not a url";

        let tickets = tickets(&server, &token, &[IMAGE, PAGE, unparsable, RAW_PNG]);

        assert!(tickets[IMAGE].as_str().unwrap().starts_with(MEDIA_PREFIX));
        assert!(tickets[RAW_PNG].as_str().unwrap().starts_with(MEDIA_PREFIX));
        assert_eq!(
            (&tickets[PAGE], &tickets[unparsable]),
            (&Value::Null, &Value::Null)
        );
        assert!(!tickets.to_string().contains(&token), "{tickets}");
    }

    #[test]
    fn a_host_without_a_connection_hosts_nothing() {
        let service = Arc::new(Service::default());
        let (server, token) = start(&service);

        let reply = ask(&server, &token, "ghe.example.com", &[IMAGE]);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap()["tickets"][IMAGE],
            Value::Null
        );
    }

    #[test_case(0; "none")]
    #[test_case(MAX_URLS + 1; "too_many")]
    fn tickets_come_for_one_to_fifty_urls(count: usize) {
        let service = Arc::new(Service::default());
        let (server, token) = start(&service);
        let urls = vec![IMAGE; count];

        let reply = ask(&server, &token, HOST, &urls);

        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(reply.body, URL_COUNT);
    }

    #[test]
    fn minting_needs_the_credential() {
        let service = Arc::new(Service::default());
        let (server, _token) = start(&service);

        let reply = server.send(Method::POST, TICKETS_PATH, |request| {
            request.json(&json!({ "source": { "kind": "integration", "host": HOST, "repo": REPO }, "urls": [IMAGE] }))
        });

        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn an_image_comes_whole_private_and_unsniffed() {
        let service = Arc::new(Service::default());
        service.answer(IMAGE, OK, &[("content-type", PNG_TYPE)], IMAGE_BYTES.into());
        let (server, token) = start(&service);

        let reply = fetch(&server, &token, IMAGE, None);

        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, IMAGE_BYTES);
        assert_eq!(sent_header(&reply, CONTENT_TYPE), Some(PNG_TYPE));
        assert_eq!(sent_header(&reply, X_CONTENT_TYPE_OPTIONS), Some(NO_SNIFF));
        let cache = sent_header(&reply, CACHE_CONTROL).unwrap();
        let seconds: i64 = cache
            .strip_prefix(PRIVATE_MAX_AGE)
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            seconds > TICKET_SECONDS - MINUTE && seconds <= TICKET_SECONDS,
            "{cache}"
        );
        assert_eq!(
            sent_header(&reply, CONTENT_SECURITY_POLICY),
            Some(MEDIA_CSP)
        );
        assert_eq!(
            sent_header(&reply, CROSS_ORIGIN_RESOURCE_POLICY),
            Some(SAME_ORIGIN)
        );
    }

    #[test]
    fn an_svg_runs_sandboxed() {
        let service = Arc::new(Service::default());
        service.answer(SVG, OK, &[("content-type", SVG_TYPE)], b"<svg/>".to_vec());
        let (server, token) = start(&service);

        let reply = fetch(&server, &token, SVG, None);

        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(
            sent_header(&reply, CONTENT_SECURITY_POLICY),
            Some(MEDIA_CSP)
        );
    }

    #[test]
    fn a_video_range_passes_through() {
        let service = Arc::new(Service::default());
        service.answer(
            VIDEO,
            PARTIAL,
            &[
                ("content-type", WEBM_TYPE),
                ("content-range", PART_RANGE),
                ("accept-ranges", "bytes"),
                ("set-cookie", "session=1"),
            ],
            VIDEO_PART.into(),
        );
        let (server, token) = start(&service);

        let reply = fetch(&server, &token, VIDEO, Some(FIRST_BYTES));

        assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(reply.body, VIDEO_PART);
        assert_eq!(sent_header(&reply, CONTENT_RANGE), Some(PART_RANGE));
        assert_eq!(sent_header(&reply, CONTENT_TYPE), Some(WEBM_TYPE));
        assert!(reply.headers.get("set-cookie").is_none());
        let forwarded = service.forwarded.lock().unwrap().clone();
        assert_eq!(
            forwarded.last().unwrap(),
            &[("range", FIRST_BYTES.to_owned())]
        );
    }

    #[test]
    fn a_kept_copy_is_revalidated() {
        let service = Arc::new(Service::default());
        service.answer(IMAGE, NOT_MODIFIED, &[("etag", ETAG_VALUE)], Vec::new());
        let (server, token) = start(&service);
        let path = tickets(&server, &token, &[IMAGE])[IMAGE]
            .as_str()
            .unwrap()
            .to_owned();

        let reply = server.send(Method::GET, &path, |request| {
            request.header(IF_NONE_MATCH, ETAG_VALUE)
        });

        assert_eq!(reply.status, StatusCode::NOT_MODIFIED);
        assert_eq!(sent_header(&reply, ETAG), Some(ETAG_VALUE));
        assert_eq!(
            service.forwarded.lock().unwrap().last().unwrap(),
            &[(IF_NONE_MATCH, ETAG_VALUE.to_owned())]
        );
    }

    #[test_case(MAX_IMAGE_BYTES + 1, None; "read_past_the_cap")]
    #[test_case(1, Some("26214401"); "declared_past_the_cap")]
    fn an_image_past_25_mib_is_refused(bytes: usize, declared: Option<&str>) {
        let service = Arc::new(Service::default());
        let mut headers = vec![("content-type", PNG_TYPE)];
        headers.extend(declared.map(|length| ("content-length", length)));
        service.answer(IMAGE, OK, &headers, vec![0; bytes]);
        let (server, token) = start(&service);

        let reply = fetch(&server, &token, IMAGE, None);

        assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test_case(RAW_PNG, OCTET_TYPE, StatusCode::OK, Some(PNG_TYPE); "named_by_its_extension")]
    #[test_case(RAW_TEXT, TEXT_TYPE, StatusCode::UNSUPPORTED_MEDIA_TYPE, None; "not_media")]
    #[test_case(IMAGE, "image/png, text/html", StatusCode::UNSUPPORTED_MEDIA_TYPE, None; "a_list_of_types")]
    #[test_case(RAW_PNG, "image/png, text/html", StatusCode::OK, Some(PNG_TYPE); "a_list_of_types_named_by_its_extension")]
    #[test_case(IMAGE, "image/x+xml", StatusCode::UNSUPPORTED_MEDIA_TYPE, None; "an_xml_subtype")]
    #[test_case(IMAGE, "IMAGE/PNG; charset=x", StatusCode::OK, Some(PNG_TYPE); "mixed_case_with_parameters")]
    fn the_type_comes_from_the_service_else_the_file_name(
        url: &str,
        declared: &str,
        status: StatusCode,
        kind: Option<&str>,
    ) {
        let service = Arc::new(Service::default());
        service.answer(url, OK, &[("content-type", declared)], IMAGE_BYTES.into());
        let (server, token) = start(&service);

        let reply = fetch(&server, &token, url, None);

        assert_eq!(reply.status, status);
        assert_eq!(sent_header(&reply, CONTENT_TYPE), kind);
    }

    #[test_case(FAILING; "server_error")]
    #[test_case(UNREACHABLE; "unreachable")]
    fn a_failing_service_is_a_bad_gateway(url: &str) {
        let service = Arc::new(Service::default());
        service.answer(FAILING, SERVER_ERROR, &[], Vec::new());
        let (server, token) = start(&service);

        let reply = fetch(&server, &token, url, None);

        assert_eq!(reply.status, StatusCode::BAD_GATEWAY);
        assert!(!reply.body.contains(UNREACHED), "{}", reply.body);
    }

    #[test_case("garbage"; "garbage")]
    #[test_case("e30.AAAA"; "forged_seal")]
    fn a_bad_ticket_opens_nothing(ticket: &str) {
        let service = Arc::new(Service::default());
        let (server, _token) = start(&service);

        let reply = server.send(Method::GET, &format!("{MEDIA_PREFIX}{ticket}"), |request| {
            request
        });

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_revision_ticket_opens_its_file_until_it_expires() {
        let (_dir, auth) = fresh_auth();
        let now = Timestamp::now().as_second();
        let minted = Sealed {
            source: revision_source(LOGO, Side::Old),
            url: None,
            device: None,
            expires: now + TICKET_SECONDS,
        };
        let ticket = mint(&auth, &minted).unwrap();
        let (_, seal) = ticket.split_once(SEAL_SEPARATOR).unwrap();
        let other_side = Sealed {
            source: revision_source(LOGO, Side::New),
            ..sealed(REPO, IMAGE, now + TICKET_SECONDS)
        };
        let forged = format!(
            "{}{SEAL_SEPARATOR}{seal}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&other_side).unwrap())
        );

        assert_eq!(open(&auth, &ticket, now), Some(minted));
        assert_eq!(open(&auth, &ticket, now + TICKET_SECONDS), None);
        assert_eq!(open(&auth, &forged, now), None);
    }

    #[test]
    fn a_revision_ticket_comes_alone_for_its_file() {
        let service = Arc::new(Service::default());
        let (server, token) = start(&service);

        let reply = ask_revision(&server, &token, &revision_source(LOGO, Side::New), &[]);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let reply = serde_json::from_str::<Value>(&reply.body).unwrap();
        assert!(
            reply["ticket"].as_str().unwrap().starts_with(MEDIA_PREFIX),
            "{reply}"
        );
        assert_eq!(reply.get("tickets"), None);
    }

    #[test]
    fn a_revision_ticket_takes_no_urls() {
        let service = Arc::new(Service::default());
        let (server, token) = start(&service);

        let reply = ask_revision(&server, &token, &revision_source(LOGO, Side::New), &[IMAGE]);

        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(reply.body, REVISION_URLS);
    }

    #[test_case(LOGO, GITHUB_RAW_TYPE, PNG_TYPE; "an_image_named_by_its_extension")]
    #[test_case(LOGO, PNG_TYPE, PNG_TYPE; "an_image_the_service_declares")]
    #[test_case(SPEC, GITHUB_RAW_TYPE, PDF_TYPE; "a_pdf")]
    #[test_case(DRAWING, GITHUB_RAW_TYPE, OCTET_TYPE; "an_svg_by_its_extension")]
    #[test_case(DRAWING, SVG_TYPE, OCTET_TYPE; "an_svg_the_service_declares")]
    #[test_case(TOOL, GITHUB_RAW_TYPE, OCTET_TYPE; "an_unknown_type")]
    #[test_case(TOOL, TEXT_TYPE, OCTET_TYPE; "text")]
    fn a_changed_file_keeps_a_preview_type_else_is_octet_stream(
        path: &str,
        declared: &str,
        kind: &str,
    ) {
        let service = Arc::new(Service::default());
        changes(&service, path, MODIFIED);
        service.answer(
            &head_contents(path),
            OK,
            &[("content-type", declared)],
            IMAGE_BYTES.into(),
        );
        let (server, token) = start(&service);

        let reply = fetch_revision(&server, &token, path, Side::New, None);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body, IMAGE_BYTES);
        assert_eq!(sent_header(&reply, CONTENT_TYPE), Some(kind));
        assert_eq!(sent_header(&reply, X_CONTENT_TYPE_OPTIONS), Some(NO_SNIFF));
        assert_eq!(
            sent_header(&reply, CONTENT_SECURITY_POLICY),
            Some(MEDIA_CSP)
        );
        assert_eq!(
            sent_header(&reply, CROSS_ORIGIN_RESOURCE_POLICY),
            Some(SAME_ORIGIN)
        );
    }

    #[test_case(LOGO, MAX_REVISION_BYTES + 1, false; "an_image_read_past_the_cap")]
    #[test_case(TOOL, MAX_REVISION_BYTES + 1, false; "bytes_read_past_the_cap")]
    #[test_case(TOOL, 1, true; "declared_past_the_cap")]
    fn a_changed_file_past_8_mib_is_refused(path: &str, bytes: usize, declare: bool) {
        let service = Arc::new(Service::default());
        changes(&service, path, MODIFIED);
        let declared = (MAX_REVISION_BYTES + 1).to_string();
        let headers: Vec<(&str, &str)> = declare
            .then_some(("content-length", declared.as_str()))
            .into_iter()
            .collect();
        service.answer(&head_contents(path), OK, &headers, vec![0; bytes]);
        let (server, token) = start(&service);

        let reply = fetch_revision(&server, &token, path, Side::New, None);

        assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn a_changed_video_range_passes_through() {
        let service = Arc::new(Service::default());
        changes(&service, CLIP, MODIFIED);
        service.answer(
            &head_contents(CLIP),
            PARTIAL,
            &[("content-range", PART_RANGE), ("accept-ranges", "bytes")],
            VIDEO_PART.into(),
        );
        let (server, token) = start(&service);

        let reply = fetch_revision(&server, &token, CLIP, Side::New, Some(FIRST_BYTES));

        assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(reply.body, VIDEO_PART);
        assert_eq!(sent_header(&reply, CONTENT_RANGE), Some(PART_RANGE));
        assert_eq!(sent_header(&reply, CONTENT_TYPE), Some(WEBM_TYPE));
        assert_eq!(
            service.forwarded.lock().unwrap().last().unwrap(),
            &[("range", FIRST_BYTES.to_owned())]
        );
    }

    #[test]
    fn a_side_the_file_is_absent_on_is_not_found() {
        let service = Arc::new(Service::default());
        changes(&service, LOGO, ADDED);
        let (server, token) = start(&service);

        let reply = fetch_revision(&server, &token, LOGO, Side::Old, None);

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    /// A server answered by the browser fixtures, its device token, and the
    /// id of its GitHub connection.
    #[cfg(debug_assertions)]
    fn fixture_server() -> (TestServer, String, String) {
        const E2E_FIXTURES: &str = "web/e2e/fixtures/integrations";
        let directory = FilePath::new(env!("CARGO_MANIFEST_DIR")).join(E2E_FIXTURES);
        let server = TestServer::start_with_integrations(Arc::new(Fixtures::new(directory)));
        let token = server.device_token();
        let connected = connect(&server, &token);
        assert_eq!(connected.status, StatusCode::CREATED, "{}", connected.body);
        let connection = serde_json::from_str::<Value>(&connected.body).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        (server, token, connection)
    }

    #[cfg(debug_assertions)]
    #[test_case(Side::Old; "old")]
    #[test_case(Side::New; "new")]
    fn the_browser_fixtures_serve_a_changed_file(side: Side) {
        const CHANGED: &str = "src/main.rs";
        let (server, token, _) = fixture_server();

        let reply = fetch_revision(&server, &token, CHANGED, side, None);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(sent_header(&reply, CONTENT_TYPE), Some(OCTET_TYPE));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_browser_fixtures_serve_the_issue_media() {
        const ISSUE_KEY: &str = "octo%2Fhello%233";
        let (server, token, connection) = fixture_server();
        let issue = server.send(
            Method::GET,
            &format!("{ISSUES_PATH}/{ISSUE_KEY}?connection={connection}&repo={REPO}"),
            |request| request.bearer_auth(&token),
        );
        assert_eq!(issue.status, StatusCode::OK, "{}", issue.body);
        let body = serde_json::from_str::<Value>(&issue.body).unwrap()["body"]
            .as_str()
            .unwrap()
            .to_owned();
        let urls: Vec<&str> = body
            .split(|char: char| char.is_whitespace() || ['(', ')'].contains(&char))
            .filter(|part| part.starts_with("https://github.com/user-attachments/"))
            .collect();
        assert_eq!(urls.len(), 2, "{body}");

        let kinds: Vec<Option<String>> = urls
            .iter()
            .map(|url| {
                let reply = fetch(&server, &token, url, None);
                assert_eq!(reply.status, StatusCode::OK, "{url}");
                sent_header(&reply, CONTENT_TYPE).map(str::to_owned)
            })
            .collect();

        assert_eq!(
            kinds,
            [Some(PNG_TYPE.to_owned()), Some(WEBM_TYPE.to_owned())]
        );
    }
}
