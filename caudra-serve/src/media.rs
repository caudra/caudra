use std::fs::File;
use std::future::{self, Future};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{self, post};
use axum::{Extension, Json, Router};
use caudra_agent::code::sheet::{SheetError, within_bound};
use caudra_agent::media_diff::{self, MediaKind, Summary, SummaryError};
use caudra_agent::session::live_media::{self, Served};
use caudra_agent::session::persist::SessionWriter;
use caudra_agent::session::shown_media::{saved_session_shows, saved_sessions_show};
use caudra_browser::render::FRAME_CSP;
pub(crate) use caudra_browser::render::SVG_FRAME_CSP;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::media::{MediaHash, MediaStore};
use caudra_storage::sessions::SessionDatabase;
use futures_util::StreamExt;
use http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH, IF_RANGE, RANGE,
};
use http::{HeaderMap, HeaderValue, StatusCode};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_util::io::ReaderStream;
use url::form_urlencoded;

use crate::auth::{
    Auth, PLAYBACK_TICKET_LIFETIME, Principal, require_admitted_origin, require_principal,
};
use crate::link::{Selection, spawn, spawn_blocking};
use crate::node::NodeState;
use crate::workbench::sheets::{
    self, CONVERSION_WAIT, CONVERSIONS, CONVERSIONS_BUSY, Converted, blocking_with,
};

pub(crate) const PREFIX: &str = "/media/";
pub(crate) const PATH: &str = "/media/{sha256}";
pub(crate) const FRAME_PATH: &str = "/media/{sha256}/frame";
pub(crate) const FRAME_TICKET_PATH: &str = "/media/{sha256}/frame-ticket";
pub(crate) const SVG_FRAME_PATH: &str = "/media/{sha256}/svg-frame";
pub(crate) const SVG_FRAME_TICKET_PATH: &str = "/media/{sha256}/svg-frame-ticket";
pub(crate) const PLAY_PATH: &str = "/media/{sha256}/play";
pub(crate) const PLAY_TICKET_PATH: &str = "/media/{sha256}/play-ticket";
pub(crate) const SHEET_PATH: &str = "/media/{sha256}/sheet";
pub(crate) const SUMMARY_PATH: &str = "/media/{sha256}/summary";
const HASH_SEGMENT: &str = "{sha256}";
const INSTANCE_FIELD: &str = "instance";
pub(crate) const CSP: &str = "sandbox; default-src 'none'; base-uri 'none'; form-action 'none'";
pub(crate) const PLAYBACK_CACHE: &str = "private, no-store";
const BYTE_RANGES: &str = "bytes";
const PLAYABLE_TYPES: [&str; 2] = ["audio/", "video/"];
pub(crate) const NOT_PLAYABLE: &str =
    "Only audio and video play in the browser. Download this file instead.";
pub(crate) const NOT_SVG: &str = "Only an SVG image opens in an SVG frame.";
const SNIFF_BYTES: usize = 4096;
/// How long a media request for a hash no stored session names waits for the saves queued
/// before it, which the tool result that named the hash may still be in.
const QUEUED_SAVES_WAIT: Duration = Duration::from_secs(5);
/// Requests that may wait for the queued saves at once. One past them is answered from what is
/// stored already.
const QUEUED_SAVES_WAITERS: usize = 64;
const HTML_KIND: Kind = ("text/html; charset=utf-8", "html");
pub(crate) const SVG_KIND: Kind = ("image/svg+xml", "svg");
pub(crate) const PDF_KIND: Kind = ("application/pdf", "pdf");

static QUEUED_SAVES_ADMISSION: Semaphore = Semaphore::const_new(QUEUED_SAVES_WAITERS);

/// The media routes a page this server served opens with a credential: the
/// stored bytes and the ticket mints. Every reply runs sandboxed, refusals
/// included, unless it set a policy of its own.
pub(crate) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(PATH, routing::get(get))
        .route(SHEET_PATH, routing::get(sheet))
        .route(SUMMARY_PATH, routing::get(summary))
        .route(FRAME_TICKET_PATH, post(frame_ticket))
        .route(SVG_FRAME_TICKET_PATH, post(svg_frame_ticket))
        .route(PLAY_TICKET_PATH, post(play_ticket))
        .route_layer(middleware::from_fn(require_principal))
        .route_layer(middleware::from_fn(require_admitted_origin))
        .layer(middleware::map_response(sandboxed))
}

/// The media routes a ticket opens, sandboxed as [`routes`] are.
pub(crate) fn frame_routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(FRAME_PATH, routing::get(frame))
        .route(SVG_FRAME_PATH, routing::get(svg_frame))
        .route(PLAY_PATH, routing::get(play))
        .layer(middleware::map_response(sandboxed))
}

async fn sandboxed(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry(CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(CSP));
    response
}

/// A sniffed content type and the file extension that goes with it.
pub(crate) type Kind = (&'static str, &'static str);

/// What a request for a stored hash gets, and which kind of reference to it
/// lets the request through.
#[derive(Clone, Copy)]
enum Delivery {
    Download,
    Play,
    Html,
    Svg,
}

impl Delivery {
    fn served(self) -> Served {
        match self {
            Self::Html => Served::Page,
            Self::Download | Self::Play | Self::Svg => Served::File,
        }
    }

    /// Where the node whose frames sit under `prefix` serves `hash` this way.
    fn path(self, prefix: &str, hash: &MediaHash) -> String {
        let route = match self {
            Self::Download => PATH,
            Self::Play => PLAY_PATH,
            Self::Html => FRAME_PATH,
            Self::Svg => SVG_FRAME_PATH,
        };
        format!("{prefix}{}", route.replace(HASH_SEGMENT, &hash.to_string()))
    }

    fn admit(self, kind: Kind) -> Result<(), Refusal> {
        match self {
            Self::Download => Ok(()),
            Self::Play if playable(kind) => Ok(()),
            Self::Play => Err(Refusal::NotPlayable),
            Self::Html if kind == HTML_KIND => Ok(()),
            Self::Html => Err(Refusal::Status(StatusCode::NOT_FOUND)),
            Self::Svg if kind == SVG_KIND => Ok(()),
            Self::Svg => Err(Refusal::NotSvg),
        }
    }
}

/// Why a media request gets no bytes. When the bytes exist but the route
/// does not serve their kind, the reply says so.
pub(crate) enum Refusal {
    Status(StatusCode),
    NotPlayable,
    NotSvg,
    Workbook(SheetError),
    Summary(SummaryError),
    Busy,
}

impl From<StatusCode> for Refusal {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::Status(status) => status.into_response(),
            Self::NotPlayable => (StatusCode::UNSUPPORTED_MEDIA_TYPE, NOT_PLAYABLE).into_response(),
            Self::NotSvg => (StatusCode::UNSUPPORTED_MEDIA_TYPE, NOT_SVG).into_response(),
            Self::Workbook(error) => sheets::refusal(&error).into_response(),
            Self::Summary(error) => sheets::summary_refusal(&error).into_response(),
            Self::Busy => (StatusCode::SERVICE_UNAVAILABLE, CONVERSIONS_BUSY).into_response(),
        }
    }
}

struct MediaFile {
    file: File,
    size: u64,
    kind: Kind,
}

#[derive(Serialize)]
pub(crate) struct FrameTicketReply {
    url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlayTicketReply {
    url: String,
    expires_at: Timestamp,
}

#[derive(Deserialize)]
pub(crate) struct TicketQuery {
    ticket: Option<String>,
}

impl TicketQuery {
    pub(crate) fn ticket(&self) -> &str {
        self.ticket.as_deref().unwrap_or_default()
    }
}

/// The root session a viewer shows a stored file in, which is searched for
/// its reference first. A routing `session` field would pick the instance.
#[derive(Deserialize)]
pub(crate) struct MediaQuery {
    in_session: Option<String>,
}

impl MediaQuery {
    fn session(&self) -> Option<SessionId> {
        self.in_session.as_deref()?.parse().ok()
    }
}

/// The stored version a summary compares with, and the kind of file both are.
#[derive(Deserialize)]
pub(crate) struct SummaryQuery {
    before: String,
    kind: MediaKind,
    #[serde(flatten)]
    media: MediaQuery,
}

pub(crate) async fn frame_ticket(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    Query(media): Query<MediaQuery>,
) -> Result<Json<FrameTicketReply>, Refusal> {
    let scope = published(&state, &hash, Delivery::Html, media.session()).await?;
    Ok(Json(frame_ticket_reply(
        &state.auth,
        scope,
        holder,
        selection.instance.as_deref(),
    )?))
}

pub(crate) async fn svg_frame_ticket(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    Query(media): Query<MediaQuery>,
) -> Result<Json<FrameTicketReply>, Refusal> {
    let scope = published(&state, &hash, Delivery::Svg, media.session()).await?;
    Ok(Json(frame_ticket_reply(
        &state.auth,
        scope,
        holder,
        selection.instance.as_deref(),
    )?))
}

/// Where `delivery` serves `hash`, once a session refers to it in a form
/// that route serves.
async fn published(
    state: &Arc<NodeState>,
    hash: &str,
    delivery: Delivery,
    shown_in: Option<SessionId>,
) -> Result<String, Refusal> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let scope = delivery.path(&state.frame_prefix, &hash);
    open(Arc::clone(state), hash, delivery, shown_in).await?;
    Ok(scope)
}

/// A single-use ticket for the frame document at `scope`.
pub(crate) fn frame_ticket_reply(
    auth: &Auth,
    scope: String,
    holder: Principal,
    instance: Option<&str>,
) -> Result<FrameTicketReply, StatusCode> {
    let ticket = auth
        .mint_workbench_ticket(scope.clone(), holder, Instant::now())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(FrameTicketReply {
        url: ticketed(&scope, ticket.expose(), instance),
    })
}

pub(crate) async fn frame(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Query(query): Query<TicketQuery>,
    Query(media): Query<MediaQuery>,
) -> Result<Response, Refusal> {
    let (body, size) = framed(state, &hash, &query, Delivery::Html, media.session()).await?;
    Ok(document(body, size, HTML_KIND, FRAME_CSP)?)
}

pub(crate) async fn svg_frame(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Query(query): Query<TicketQuery>,
    Query(media): Query<MediaQuery>,
) -> Result<Response, Refusal> {
    let (body, size) = framed(state, &hash, &query, Delivery::Svg, media.session()).await?;
    Ok(svg_document(body, size)?)
}

/// The bytes a fresh single-use ticket opens as a frame document.
async fn framed(
    state: Arc<NodeState>,
    hash: &str,
    query: &TicketQuery,
    delivery: Delivery,
    shown_in: Option<SessionId>,
) -> Result<(Body, u64), Refusal> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    state
        .auth
        .redeem_workbench_ticket(
            query.ticket(),
            &delivery.path(&state.frame_prefix, &hash),
            Instant::now(),
        )
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let MediaFile { file, size, .. } = open(state, hash, delivery, shown_in).await?;
    let body = Body::from_stream(ReaderStream::new(
        tokio::fs::File::from_std(file).take(size),
    ));
    Ok((body, size))
}

pub(crate) fn svg_document(body: Body, size: u64) -> Result<Response, StatusCode> {
    document(body, size, SVG_KIND, SVG_FRAME_CSP)
}

fn document(body: Body, size: u64, kind: Kind, csp: &'static str) -> Result<Response, StatusCode> {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind.0));
    headers.insert(CONTENT_LENGTH, header(&size.to_string())?);
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(csp));
    Ok(response)
}

pub(crate) async fn play_ticket(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
) -> Result<Json<PlayTicketReply>, Refusal> {
    let scope = published(&state, &hash, Delivery::Play, None).await?;
    Ok(Json(play_ticket_reply(
        &state.auth,
        scope,
        holder,
        selection.instance.as_deref(),
    )?))
}

/// A ticket for every request a media element sends for `scope` until it
/// expires, and when that is.
pub(crate) fn play_ticket_reply(
    auth: &Auth,
    scope: String,
    holder: Principal,
    instance: Option<&str>,
) -> Result<PlayTicketReply, StatusCode> {
    let expires_at = Timestamp::now()
        .checked_add(PLAYBACK_TICKET_LIFETIME)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let ticket = auth
        .mint_playback_ticket(scope.clone(), holder, Instant::now())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(PlayTicketReply {
        url: ticketed(&scope, ticket.expose(), instance),
        expires_at,
    })
}

/// Audio or video for a media element that sends a playback ticket, in the
/// range it asks for. The reply ends when the ticket's device signs out.
pub(crate) async fn play(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Query(query): Query<TicketQuery>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let closed = state
        .auth
        .admit_playback_ticket(
            query.ticket(),
            &Delivery::Play.path(&state.frame_prefix, &hash),
            Instant::now(),
        )
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let MediaFile { file, size, kind } = open(state, hash, Delivery::Play, None).await?;
    let response = ranged(file, size, None, &headers, closed.cancelled_owned()).await?;
    Ok(playback(response, kind))
}

/// What every playback reply carries, for a stored hash or a project file:
/// no copy kept, the sniffed type, and the media sandbox.
pub(crate) fn playback(mut response: Response, kind: Kind) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (CACHE_CONTROL, PLAYBACK_CACHE),
        (CONTENT_TYPE, kind.0),
        (ACCEPT_RANGES, BYTE_RANGES),
        (CONTENT_SECURITY_POLICY, CSP),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

pub(crate) fn playable(kind: Kind) -> bool {
    PLAYABLE_TYPES
        .iter()
        .any(|prefix| kind.0.starts_with(prefix))
}

fn ticketed(scope: &str, ticket: &str, instance: Option<&str>) -> String {
    let separator = if scope.contains('?') { '&' } else { '?' };
    let mut url = format!("{scope}{separator}ticket={ticket}");
    if let Some(instance) = instance {
        form_urlencoded::Serializer::new(&mut url).append_pair(INSTANCE_FIELD, instance);
    }
    url
}

pub(crate) async fn get(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Query(query): Query<MediaQuery>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let etag = format!("\"{hash}\"");
    let MediaFile { file, size, kind } =
        open(state, hash, Delivery::Download, query.session()).await?;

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
        ranged(file, size, Some(&etag), &headers, future::pending()).await?
    };
    let headers = response.headers_mut();
    headers.insert(ETAG, header(&etag)?);
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static(BYTE_RANGES));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind.0));
    headers.insert(
        CONTENT_DISPOSITION,
        header(&format!("inline; filename=\"media.{}\"", kind.1))?,
    );
    Ok(response)
}

/// The stored workbook `hash` names, as the web viewer's engine loads it.
pub(crate) async fn sheet(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Query(query): Query<MediaQuery>,
) -> Result<Converted, Refusal> {
    let hash: MediaHash = hash.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let MediaFile { mut file, size, .. } =
        open(state, hash, Delivery::Download, query.session()).await?;
    spawn_blocking(move || {
        within_bound(size)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        sheets::convert(&bytes, false)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(Refusal::Workbook)
}

/// What changed from the stored version `before` to this one, both of a file of `kind` that a
/// session refers to: a workbook compared in the sheet engine's process, under its bounds. It
/// waits for one of the conversions that workbooks share before either version is looked up or
/// opened, and keeps it until the comparison ends, even when the page is gone.
pub(crate) async fn summary(
    State(state): State<Arc<NodeState>>,
    Path(hash): Path<String>,
    Query(query): Query<SummaryQuery>,
) -> Result<Json<Summary>, Refusal> {
    let parse = |hash: &str| hash.parse::<MediaHash>().map_err(|_| StatusCode::NOT_FOUND);
    let (old, new) = (parse(&query.before)?, parse(&hash)?);
    let permit = timeout(CONVERSION_WAIT, CONVERSIONS.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or(Refusal::Busy)?;
    let (session, kind) = (query.media.session(), query.kind);
    spawn(async move {
        let old = open(Arc::clone(&state), old, Delivery::Download, session).await?;
        let new = open(state, new, Delivery::Download, session).await?;
        blocking_with(permit, move || {
            let (old, new) = (bounded_bytes(old, kind)?, bounded_bytes(new, kind)?);
            media_diff::summarize(kind, Some(&old), Some(&new)).map_err(Refusal::Summary)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map(Json)
}

/// The bytes of `media`, refused past the bound for files of `kind`: before any is read when its
/// size says so, and after one byte past the bound when the file grew since.
fn bounded_bytes(media: MediaFile, kind: MediaKind) -> Result<Vec<u8>, Refusal> {
    let max = kind.max_bytes();
    if media.size > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE.into());
    }
    let mut bytes = Vec::new();
    media
        .file
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    match bytes.len() as u64 > max {
        true => Err(StatusCode::PAYLOAD_TOO_LARGE.into()),
        false => Ok(bytes),
    }
}

/// The `size` bytes of `file`, or the one range `headers` asks for while
/// `etag` still names them, until `until` cuts the reply short.
pub(crate) async fn ranged(
    file: File,
    size: u64,
    etag: Option<&str>,
    headers: &HeaderMap,
    until: impl Future<Output = ()> + Send + 'static,
) -> Result<Response, StatusCode> {
    let selected = headers
        .get(RANGE)
        .filter(|_| {
            headers
                .get(IF_RANGE)
                .is_none_or(|value| etag.is_some_and(|etag| value == etag))
        })
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| byte_range(value, size))
        });
    let partial = selected.is_some();
    let Some(range) = selected.unwrap_or(Some(0..size)) else {
        return Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(CONTENT_RANGE, format!("bytes */{size}"))],
        )
            .into_response());
    };
    let length = range.end - range.start;
    let mut file = tokio::fs::File::from_std(file);
    file.seek(SeekFrom::Start(range.start))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut response =
        Body::from_stream(ReaderStream::new(file.take(length)).take_until(until)).into_response();
    if partial {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        response.headers_mut().insert(
            CONTENT_RANGE,
            header(&format!("bytes {}-{}/{size}", range.start, range.end - 1))?,
        );
    }
    response
        .headers_mut()
        .insert(CONTENT_LENGTH, header(&length.to_string())?);
    Ok(response)
}

/// The stored file `hash` names, once a session the caller may see refers to
/// it in a form `delivery` serves. `shown_in` is searched first, and only
/// while it is visible. A session hands its clients a tool result before its
/// writer stores it, so a hash no stored session names yet is looked up again
/// once the saves queued so far are on disk.
async fn open(
    state: Arc<NodeState>,
    hash: MediaHash,
    delivery: Delivery,
    shown_in: Option<SessionId>,
) -> Result<MediaFile, Refusal> {
    let served = delivery.served();
    let named = |held| stored_reference(&state, &hash, served, shown_in, held);
    if !named(None).await? {
        let (written, held) = if let Ok(_admitted) = QUEUED_SAVES_ADMISSION.try_acquire() {
            let host = Arc::clone(&state.host);
            let target = hash.clone();
            let (written, held) = tokio::join!(
                queued_saves_written(&state.state_dir),
                spawn_blocking(move || host.held_media(&target, served, shown_in)),
            );
            (
                written,
                held.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
            )
        } else {
            (false, None)
        };
        if (shown_in.is_none() && !written && held.is_none())
            || !named(Some(held.unwrap_or_default())).await?
        {
            return Err(StatusCode::NOT_FOUND.into());
        }
    }
    spawn_blocking(move || -> Result<MediaFile, Refusal> {
        let mut file =
            File::open(MediaStore::new(&state.state_dir).path(&hash)).map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            })?;
        let size = file
            .metadata()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .len();
        let kind = sniff(&mut file).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        delivery.admit(kind)?;
        Ok(MediaFile { file, size, kind })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

/// [`referenced`] on a database connection of its own, closed before it answers, so no request
/// holds one while it waits for the writer.
async fn stored_reference(
    state: &Arc<NodeState>,
    hash: &MediaHash,
    served: Served,
    shown_in: Option<SessionId>,
    held: Option<Vec<SessionId>>,
) -> Result<bool, StatusCode> {
    let (state, hash) = (Arc::clone(state), hash.clone());
    spawn_blocking(move || {
        let started = Instant::now();
        let database =
            SessionDatabase::open_read_only(&state.state_dir).map_err(|_| StatusCode::NOT_FOUND)?;
        let recheck = held.is_some();
        let granted = referenced(&state, &database, &hash, served, shown_in, held)?;
        tracing::debug!(
            hinted = shown_in.is_some(),
            recheck,
            granted,
            elapsed_ms = started.elapsed().as_millis(),
            "checked media visibility"
        );
        Ok(granted)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

/// Whether a session the caller may see now names `hash` in a form `delivery` serves, in its
/// record or in what a call it is running here has shown its clients. A session no longer
/// saved, deleted, holds no grant.
fn referenced(
    state: &NodeState,
    database: &SessionDatabase,
    hash: &MediaHash,
    served: Served,
    shown_in: Option<SessionId>,
    held: Option<Vec<SessionId>>,
) -> Result<bool, StatusCode> {
    let visible = state
        .host
        .session_visibility()
        .snapshot(&state.state_dir)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let hinted_only = shown_in.is_some() && held.is_none();
    let granted = live_media::publishers(&state.state_dir, hash, served)
        .into_iter()
        .chain(held.into_iter().flatten())
        .filter(|session| visible.contains(*session));
    if !database
        .saved_among(granted)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .is_empty()
    {
        return Ok(true);
    }
    let shown = shown_in.filter(|session| visible.contains(*session));
    match shown.map(|session| saved_session_shows(database, session, hash, served)) {
        Some(Ok(true)) => Ok(true),
        Some(Err(error)) => Err(error),
        _ if hinted_only => Ok(false),
        _ => saved_sessions_show(database, hash, served, |id| visible.contains(id)),
    }
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// Waits up to [`QUEUED_SAVES_WAIT`] for the saves this process's sessions queued so far to
/// reach disk, on the notice every waiter for the writer's next pass shares. False when none
/// run here or the writer did not answer in time.
async fn queued_saves_written(state_dir: &StateDir) -> bool {
    let Some(notice) = SessionWriter::running(state_dir).map(|writer| writer.pass_notice()) else {
        return false;
    };
    timeout(QUEUED_SAVES_WAIT, notice.given()).await.is_ok()
}

/// The kind of `file` from its first bytes, leaving it at its start.
pub(crate) fn sniff(file: &mut File) -> io::Result<Kind> {
    let mut prefix = [0; SNIFF_BYTES];
    let count = file.read(&mut prefix)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(content_type(&prefix[..count]))
}

fn header(value: &str) -> Result<HeaderValue, StatusCode> {
    HeaderValue::from_str(value).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn byte_range(value: &str, size: u64) -> Option<Range<u64>> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if size == 0
        || !start
            .bytes()
            .chain(end.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if start.is_empty() {
        let count: u64 = end.parse().ok()?;
        return (count > 0).then_some(size.saturating_sub(count)..size);
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        size
    } else {
        end.parse::<u64>().ok()?.saturating_add(1).min(size)
    };
    (start < end && start < size).then_some(start..end)
}

pub(crate) fn content_type(bytes: &[u8]) -> Kind {
    let bytes = &bytes[..bytes.len().min(SNIFF_BYTES)];
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ("image/png", "png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return ("image/jpeg", "jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return ("image/gif", "gif");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return ("image/webp", "webp");
    }
    if bytes.get(4..8) == Some(b"ftyp") && matches!(bytes.get(8..12), Some(b"avif" | b"avis")) {
        return ("image/avif", "avif");
    }
    if bytes.starts_with(b"BM") && bytes.get(6..10) == Some(&[0; 4]) {
        return ("image/bmp", "bmp");
    }
    if bytes.starts_with(b"%PDF-") {
        return PDF_KIND;
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return ("audio/wav", "wav");
    }
    if bytes.starts_with(b"OggS") {
        return ("audio/ogg", "ogg");
    }
    if bytes.starts_with(b"fLaC") {
        return ("audio/flac", "flac");
    }
    if bytes.starts_with(b"ID3") || bytes.starts_with(b"\xff\xfb") {
        return ("audio/mpeg", "mp3");
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        return ("video/mp4", "mp4");
    }
    if bytes.starts_with(b"\x1a\x45\xdf\xa3") {
        return ("video/webm", "webm");
    }
    let text = String::from_utf8_lossy(bytes);
    let text = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    if text.starts_with("<svg") || text.starts_with("<?xml") && text.contains("<svg") {
        return SVG_KIND;
    }
    if text.starts_with("<!doctype html") || text.starts_with("<html") {
        return HTML_KIND;
    }
    if !bytes.contains(&0) && str::from_utf8(bytes).is_ok() {
        return ("text/plain; charset=utf-8", "txt");
    }
    ("application/octet-stream", "bin")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use caudra_agent::code::output::{
        CodeCall, CodeCallStatus, CodeOutput, CodeProgressEvent, HostedResult,
    };
    use caudra_agent::session::live_media::LiveMedia;
    use caudra_agent::session::persist::SessionWriter;
    use caudra_agent::tools::native::html_render;
    use caudra_agent::types::RenderDisplay;
    use caudra_agent::{AgentEvent, Envelope, History, StoredSession, ToolDoneEvent, ToolOutput};
    use caudra_providers::{ContentBlock, Message, Role};
    use caudra_storage::id::SessionId;
    use caudra_storage::media::{MediaHash, MediaStore, StoredMedia};
    use caudra_storage::sessions::{
        PendingConversationRevert, SESSIONS_DB_FILE, SessionDatabase, SessionLease,
    };
    use flume::Selector;
    use http::header::{
        ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
        CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE, REFERRER_POLICY,
        X_CONTENT_TYPE_OPTIONS,
    };
    use http::{Method, StatusCode};
    use jiff::Timestamp;
    use serde_json::{Value, json};
    use test_case::test_case;
    use url::form_urlencoded;

    use super::{
        BYTE_RANGES, CSP, Delivery, FRAME_CSP, FrameTicketReply, INSTANCE_FIELD, MediaFile,
        MediaKind, NOT_PLAYABLE, NOT_SVG, PLAYBACK_CACHE, PREFIX, PlayTicketReply,
        QUEUED_SAVES_ADMISSION, QUEUED_SAVES_WAITERS, Refusal, SVG_FRAME_CSP, SVG_KIND,
        bounded_bytes, frame_ticket_reply, play_ticket_reply, ticketed,
    };
    use crate::auth::{PLAYBACK_TICKET_LIFETIME, Principal, TICKET_LIFETIME};
    use crate::devices::DEVICES_PATH;
    use crate::node::{SELF_FRAME_PREFIX, SELF_PREFIX};
    use crate::routes::{INTERFACE_SANDBOX, NO_REFERRER, NO_SNIFF, NO_STORE};
    use crate::test_server::TestServer;
    use crate::workbench::{self, file_scope};

    const HTML: &str = "<!doctype html><h1>Preview</h1>";
    const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    const STYLED_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><style>rect{fill:red}</style><rect style=\"stroke:blue\" width=\"4\" height=\"4\"/></svg>";
    const VIDEO: &[u8] = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom";
    const AUDIO: &[u8] = b"OggS\0\x02\0\0\0\0\0\0\0\0";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    const VIEW_BOX: [f64; 4] = [0.0, 0.0, 4.0, 4.0];
    const SECRET: &[u8] = b"a file only a hidden session holds";
    const REWOUND_PAGE_OPENED: &str = "a page only a rewound turn rendered must not open";
    const UNDONE_REWIND_CLOSED: &str = "undoing the rewind must open its turn's page again";
    const PAST_BOUND_WAITED: &str = "a request past the waiting bound must not wait for the writer";
    const UNREADABLE_SESSION_CLOSED: &str =
        "a saved session that cannot be read must not close media another session shows";
    const WAITING_REQUESTS: usize = 4;
    const VIDEO_TYPE: &str = "video/mp4";
    const AUDIO_TYPE: &str = "audio/ogg";
    const FRAME_TICKET: &str = "frame-ticket";
    const SVG_FRAME_TICKET: &str = "svg-frame-ticket";
    const PLAY_TICKET: &str = "play-ticket";
    const MODEL: &str = "test/model";
    const CALL: &str = "media-call";
    const TASK_CALL: &str = "task-call";
    const CHILD_CALL: &str = "child-call";
    const TASK_TOOL: &str = "task";
    const CODE_TOOL: &str = "code";
    const SAVED_PATH: &str = "saved.bin";
    const FIXTURE_BYTES: &[u8] = b"hello";
    const FIXTURE_TICKET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const FIXTURE_WORKTREE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const FIXTURE_VIDEO: &str = "recordings/run 1.mp4";
    const FIXTURE_VERSION: &str = "0123456789abcdef0123456789abcdef";
    const FIXTURE_SVG: &str = "docs/diagram.svg";
    const FIXTURE_FOLDER: &str = "build/out & logs";
    const WHOLE_WORKTREE: &str = "";
    const FIXTURE_INSTANCE: &str = "instance/one &two";
    const ENCODED_INSTANCE: &str = "instance%2Fone+%26two";
    const TICKET_FIELD: &str = "ticket";
    const FIXTURE_EXPIRY: i64 = 1_800_000_000;
    const FRAME_FIXTURE: &str = "web/client/src/media/frame-ticket.json";
    const PLAY_FIXTURE: &str = "web/client/src/media/play-ticket.json";
    const SVG_FRAME_FIXTURE: &str = "web/client/src/media/svg-frame-ticket.json";
    const DOWNLOAD_FIXTURE: &str = "web/client/src/media/download-ticket.json";
    const SESSION_FIELD: &str = "in_session";
    const MALFORMED_SESSION: &str = "not-a-session";

    enum Change {
        AnotherHash,
        OwnSignOut,
        EverySignOut,
        AnotherSignOut,
    }

    /// A stored version that grows past the bound after its size was looked up is refused, not
    /// read whole.
    #[test]
    fn a_version_that_grew_past_the_bound_after_its_size_was_read_is_refused() {
        let kind = MediaKind::Drawing;
        let file = tempfile::tempfile().unwrap();
        let media = MediaFile {
            file: file.try_clone().unwrap(),
            size: 0,
            kind: SVG_KIND,
        };
        file.set_len(kind.max_bytes() + 1).unwrap();

        let refused = bounded_bytes(media, kind);

        assert!(matches!(
            refused,
            Err(Refusal::Status(StatusCode::PAYLOAD_TOO_LARGE))
        ));
    }

    fn seeded(server: &TestServer, bytes: &[u8]) -> String {
        seeded_with(server, bytes, |output| output)
    }

    fn seeded_with(
        server: &TestServer,
        bytes: &[u8],
        wrap: impl FnOnce(ToolOutput) -> ToolOutput,
    ) -> String {
        let media = MediaStore::new(&server.state_dir).put(bytes).unwrap();
        let path = html_render::url(&media);
        save(
            server,
            wrap(ToolOutput::HtmlRender {
                bytes: media.bytes,
                media,
                title: None,
                display: RenderDisplay::Artifact,
            }),
        );
        path
    }

    /// Media a session saved as a file, which any viewer may show but no
    /// HTML frame runs.
    fn saved(server: &TestServer, bytes: &[u8]) -> String {
        let media = MediaStore::new(&server.state_dir).put(bytes).unwrap();
        let path = format!("{SELF_PREFIX}{PREFIX}{}", media.sha256);
        save(
            server,
            ToolOutput::SavedImage {
                path: SAVED_PATH.into(),
                text: String::new(),
                media: Some(media),
                generated: None,
            },
        );
        path
    }

    /// Where the frame routes of the media at `path` sit.
    fn framed(path: &str) -> String {
        path.replacen(SELF_PREFIX, SELF_FRAME_PREFIX, 1)
    }

    /// Saves a session whose one turn's call `CALL` produced `output`.
    fn save(server: &TestServer, output: ToolOutput) -> SessionId {
        let mut session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
        push(&mut session, call_turn(CALL, html_render::NAME));
        session.insert_tool_output(CALL.into(), output);
        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();
        session.id
    }

    fn ticket_reply(server: &TestServer, path: &str, minting: &str, token: &str) -> Value {
        let reply = server.send(Method::POST, &format!("{path}/{minting}"), |request| {
            request.bearer_auth(token)
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn ticket(server: &TestServer, path: &str, minting: &str, token: &str) -> String {
        ticket_reply(server, path, minting, token)["url"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// The hub refuses a request without a token before the node sees it,
    /// under the policy it adds to every node interface.
    #[test_case(false, StatusCode::UNAUTHORIZED, INTERFACE_SANDBOX; "no_token")]
    #[test_case(true, StatusCode::OK, CSP; "device_token")]
    fn media_requires_authentication(authenticated: bool, status: StatusCode, policy: &str) {
        let server = TestServer::start();
        let path = seeded(&server, HTML.as_bytes());
        let token = server.device_token();
        let reply = server.send(Method::GET, &path, |request| {
            if authenticated {
                request.bearer_auth(token)
            } else {
                request
            }
        });
        assert_eq!(reply.status, status);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], policy);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
    }

    #[test_case("invalid"; "invalid_hash")]
    #[test_case("missing"; "unknown_hash")]
    #[test_case("unreferenced"; "unreferenced_hash")]
    fn media_rejects_unavailable_hashes(kind: &str) {
        let server = TestServer::start();
        seeded(&server, HTML.as_bytes());
        let hash = match kind {
            "invalid" => "invalid".into(),
            "unreferenced" => MediaStore::new(&server.state_dir)
                .put(SVG.as_bytes())
                .unwrap()
                .sha256
                .to_string(),
            _ => MediaHash::of(SVG.as_bytes()).to_string(),
        };
        let reply = server.send(
            Method::GET,
            &format!("{SELF_PREFIX}{PREFIX}{hash}"),
            |request| request.bearer_auth(server.device_token()),
        );
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
    }

    /// The stored-workbook route converts each workbook in the sheet engine, which the test server
    /// runs in its own process in debug builds only: a release build would start this test binary
    /// as the engine.
    #[cfg(debug_assertions)]
    mod workbooks {
        use caudra_agent::ToolOutput;
        use caudra_agent::code::sheet::book::{Book, CellInput};
        use caudra_agent::code::sheet::{SheetAction, SheetOutput};
        use caudra_agent::media_diff::{MediaKind, summarize};
        use caudra_storage::media::{MediaHash, MediaStore, StoredMedia};
        use http::header::CACHE_CONTROL;
        use http::{Method, StatusCode};
        use serde_json::Value;
        use test_case::test_case;

        use super::{PNG, SESSION_FIELD, save, saved};
        use crate::media::PREFIX;
        use crate::node::SELF_PREFIX;
        use crate::routes::NO_STORE;
        use crate::test_server::TestServer;
        use crate::workbench::sheets::{
            CONVERSIONS, CONVERSIONS_BUSY, MAX_CONVERSIONS, SHEET_HASH_HEADER,
        };

        const SHEET_ROUTE: &str = "/sheet";
        const SUMMARY_ROUTE: &str = "/summary";
        const WORKBOOK_KIND: &str = "workbook";
        const DRAWING_KIND: &str = "drawing";
        const RENAMED: &str = "Total";
        const SHEET: &str = "Q1";
        const CELL: &str = "Item";
        const WORKBOOK_PATH: &str = "/project/budget.xlsx";

        #[derive(PartialEq)]
        enum Refused {
            NoToken,
            NotShown,
            NoWorkbook,
        }

        fn workbook() -> Vec<u8> {
            let mut book = Book::create(&[SHEET.to_owned()]).unwrap();
            book.set(0, 1, 1, &CellInput::Typed(CELL.to_owned()))
                .unwrap();
            book.save().unwrap()
        }

        fn sheet_call(media: StoredMedia, before_media: Option<StoredMedia>) -> ToolOutput {
            ToolOutput::Sheet(SheetOutput {
                action: SheetAction::Write,
                path: WORKBOOK_PATH.into(),
                media,
                before_media,
                step: None,
                follows: None,
                sheets: vec![SHEET.into()],
                changed: Vec::new(),
                more: 0,
                refused: Vec::new(),
                more_refused: 0,
                copied_from: None,
                preview: None,
                text: String::new(),
                tells: false,
            })
        }

        fn engine_path(media: &StoredMedia) -> String {
            format!("{SELF_PREFIX}{PREFIX}{}{SHEET_ROUTE}", media.sha256)
        }

        /// Where the engine reads `xlsx` once a `sheet` call stored it, and a session shows the call
        /// when `shown`.
        fn stored_workbook(server: &TestServer, xlsx: &[u8], shown: bool) -> String {
            let media = MediaStore::new(&server.state_dir).put(xlsx).unwrap();
            let path = engine_path(&media);
            if shown {
                save(server, sheet_call(media, None));
            }
            path
        }

        #[test]
        fn a_stored_workbook_reaches_the_engine_once_a_session_shows_it() {
            let server = TestServer::start();
            let xlsx = workbook();
            let path = stored_workbook(&server, &xlsx, true);
            let reply = server.send_raw(Some(server.origin()), Method::GET, &path, |request| {
                request.bearer_auth(server.device_token())
            });
            assert_eq!(reply.status, StatusCode::OK);
            assert_eq!(
                reply.headers[SHEET_HASH_HEADER],
                MediaHash::of(&xlsx).to_string().as_str()
            );
            assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
            assert_eq!(Book::from_bytes(&reply.body).unwrap().shown(0, 1, 1), CELL);
        }

        #[test_case(false, StatusCode::NOT_FOUND ; "until_a_session_shows_the_edit")]
        #[test_case(true, StatusCode::OK ; "once_a_session_shows_the_edit")]
        fn the_version_an_edit_started_from_reaches_the_engine(shown: bool, status: StatusCode) {
            let server = TestServer::start();
            let store = MediaStore::new(&server.state_dir);
            let before = store.put(&workbook()).unwrap();
            let path = engine_path(&before);
            if shown {
                let after = Book::create(&[SHEET.to_owned()]).unwrap().save().unwrap();
                save(
                    &server,
                    sheet_call(store.put(&after).unwrap(), Some(before)),
                );
            }
            let reply = server.send(Method::GET, &path, |request| {
                request.bearer_auth(server.device_token())
            });
            assert_eq!(reply.status, status, "{}", reply.body);
        }

        #[test_case(Refused::NoToken, StatusCode::UNAUTHORIZED ; "without_a_token")]
        #[test_case(Refused::NotShown, StatusCode::NOT_FOUND ; "a_version_no_session_shows")]
        #[test_case(Refused::NoWorkbook, StatusCode::UNPROCESSABLE_ENTITY ; "stored_media_that_is_no_workbook")]
        fn a_stored_workbook_the_engine_cannot_reach_is_refused(
            refused: Refused,
            status: StatusCode,
        ) {
            let server = TestServer::start();
            let path = match refused {
                Refused::NoWorkbook => format!("{}{SHEET_ROUTE}", saved(&server, PNG)),
                _ => stored_workbook(&server, &workbook(), refused != Refused::NotShown),
            };
            let reply = server.send(Method::GET, &path, |request| match refused {
                Refused::NoToken => request,
                _ => request.bearer_auth(server.device_token()),
            });
            assert_eq!(reply.status, status, "{}", reply.body);
        }

        /// Where the node tells what changed from `before` to `after`, both of `kind`.
        fn summary_path(after: &StoredMedia, before: &StoredMedia, kind: &str) -> String {
            format!(
                "{SELF_PREFIX}{PREFIX}{}{SUMMARY_ROUTE}?before={}&kind={kind}",
                after.sha256, before.sha256
            )
        }

        /// A workbook edit a session shows when `shown`: [`workbook`] with its cell renamed to
        /// [`RENAMED`], and the path of its summary as `kind`.
        fn edited(server: &TestServer, shown: bool, kind: &str) -> (Vec<u8>, Vec<u8>, String) {
            let store = MediaStore::new(&server.state_dir);
            let (old, mut book) = (workbook(), Book::create(&[SHEET.to_owned()]).unwrap());
            book.set(0, 1, 1, &CellInput::Typed(RENAMED.to_owned()))
                .unwrap();
            let new = book.save().unwrap();
            let (before, after) = (store.put(&old).unwrap(), store.put(&new).unwrap());
            let path = summary_path(&after, &before, kind);
            if shown {
                save(server, sheet_call(after, Some(before)));
            }
            (old, new, path)
        }

        #[test]
        fn a_workbook_edit_is_summarized_from_the_version_it_started_from() {
            let server = TestServer::start();
            let (old, new, path) = edited(&server, true, WORKBOOK_KIND);

            let reply = server.send(Method::GET, &path, |request| {
                request.bearer_auth(server.device_token())
            });

            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let expected = summarize(MediaKind::Workbook, Some(&old), Some(&new)).unwrap();
            assert!(expected.text.contains(RENAMED), "{}", expected.text);
            assert_eq!(
                serde_json::from_str::<Value>(&reply.body).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }

        #[test_case(Refused::NoToken, WORKBOOK_KIND, StatusCode::UNAUTHORIZED ; "without_a_token")]
        #[test_case(Refused::NotShown, WORKBOOK_KIND, StatusCode::NOT_FOUND ; "versions_no_session_shows")]
        #[test_case(Refused::NoWorkbook, DRAWING_KIND, StatusCode::UNPROCESSABLE_ENTITY ; "versions_of_another_kind")]
        fn a_summary_of_versions_it_cannot_compare_is_refused(
            refused: Refused,
            kind: &str,
            status: StatusCode,
        ) {
            let server = TestServer::start();
            let (_, _, path) = edited(&server, refused != Refused::NotShown, kind);

            let reply = server.send(Method::GET, &path, |request| match refused {
                Refused::NoToken => request,
                _ => request.bearer_auth(server.device_token()),
            });

            assert_eq!(reply.status, status, "{}", reply.body);
        }

        /// Each version is shown by a session of its own, one the caller sees and one it does
        /// not: the summary is refused, whichever version the hidden session shows, until the
        /// caller sees both sessions.
        #[test_case(true ; "the_hidden_session_shows_the_old_version")]
        #[test_case(false ; "the_hidden_session_shows_the_new_version")]
        fn a_summary_needs_both_versions_shown_by_sessions_the_caller_sees(hides_old: bool) {
            let (server, host) = TestServer::start_restricted();
            let (old, new, path) = edited(&server, false, WORKBOOK_KIND);
            let store = MediaStore::new(&server.state_dir);
            let (old, new) = (store.put(&old).unwrap(), store.put(&new).unwrap());
            let (hidden, seen) = match hides_old {
                true => (old, new),
                false => (new, old),
            };
            let hidden = save(&server, sheet_call(hidden, None));
            let seen = save(&server, sheet_call(seen, None));
            let ask = || {
                server.send(
                    Method::GET,
                    &format!("{path}&{SESSION_FIELD}={seen}"),
                    |request| request.bearer_auth(server.device_token()),
                )
            };

            host.show_only([seen]);
            assert_eq!(ask().status, StatusCode::NOT_FOUND);
            host.show_only([seen, hidden]);
            assert_eq!(ask().status, StatusCode::OK);
        }

        /// A version no session shows would be refused by its lookup, so a busy answer for it
        /// means the lookup never ran.
        #[test_case(true ; "shown_versions")]
        #[test_case(false ; "before_either_version_is_looked_up")]
        fn a_summary_past_the_conversions_at_once_is_refused(shown: bool) {
            let server = TestServer::start();
            let (_, _, path) = edited(&server, shown, WORKBOOK_KIND);
            let _held = server
                .block_on(CONVERSIONS.acquire_many(MAX_CONVERSIONS as u32))
                .unwrap();

            let reply = server.send(Method::GET, &path, |request| {
                request.bearer_auth(server.device_token())
            });

            assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(reply.body, CONVERSIONS_BUSY);
        }
    }

    #[test_case(HTML.as_bytes(), FRAME_TICKET, false; "html_frame")]
    #[test_case(SVG.as_bytes(), SVG_FRAME_TICKET, false; "svg_frame")]
    #[test_case(VIDEO, PLAY_TICKET, false; "video_playback")]
    #[test_case(HTML.as_bytes(), FRAME_TICKET, true; "private_html_frame")]
    #[test_case(SVG.as_bytes(), SVG_FRAME_TICKET, true; "private_svg_frame")]
    #[test_case(VIDEO, PLAY_TICKET, true; "private_video_playback")]
    fn restricted_media_withdraws_downloads_and_tickets(
        bytes: &[u8],
        minting: &str,
        private: bool,
    ) {
        let (server, host) = if private {
            (TestServer::start(), None)
        } else {
            let (server, host) = TestServer::start_restricted();
            (server, Some(host))
        };
        let media = MediaStore::new(&server.state_dir).put(bytes).unwrap();
        let path = format!("{SELF_PREFIX}{PREFIX}{}", media.sha256);
        let id = save(
            &server,
            ToolOutput::HtmlRender {
                bytes: media.bytes,
                media,
                title: None,
                display: RenderDisplay::Artifact,
            },
        );
        if let Some(host) = &host {
            host.show_only([id]);
        }
        let token = server.device_token();
        let url = ticket(&server, &path, minting, &token);
        assert_eq!(
            server
                .send(Method::GET, &path, |request| request.bearer_auth(&token))
                .status,
            StatusCode::OK
        );

        let _lease =
            private.then(|| SessionLease::acquire_private(&server.state_dir, id, true).unwrap());
        if let Some(host) = &host {
            host.show_only([]);
        }
        for path in [
            path.clone(),
            format!("{SELF_PREFIX}{PREFIX}{}", MediaHash::of(FIXTURE_BYTES)),
        ] {
            assert_eq!(
                server
                    .send(Method::GET, &path, |request| request.bearer_auth(&token))
                    .status,
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                server
                    .send(Method::POST, &format!("{path}/{minting}"), |request| {
                        request.bearer_auth(&token)
                    })
                    .status,
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            server.send(Method::GET, &url, |request| request).status,
            StatusCode::NOT_FOUND
        );
    }

    #[test_case(HTML, "text/html; charset=utf-8"; "html")]
    #[test_case(SVG, "image/svg+xml"; "svg")]
    fn media_is_sniffed_and_sandboxed(body: &str, mime: &str) {
        let server = TestServer::start();
        let path = seeded(&server, body.as_bytes());
        let token = server.device_token();
        let reply = server.send(Method::GET, &path, |request| request.bearer_auth(&token));
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, body);
        assert_eq!(reply.headers[CONTENT_TYPE], mime);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
        assert!(
            reply.headers[CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("inline; filename=\"media.")
        );
        let cached = server.send(Method::GET, &path, |request| {
            request
                .bearer_auth(&token)
                .header(IF_NONE_MATCH, &reply.headers[ETAG])
        });
        assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
        assert!(cached.body.is_empty());
        assert_eq!(cached.headers[CONTENT_SECURITY_POLICY], CSP);
        assert_eq!(cached.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        for sent in [&reply, &cached] {
            assert_eq!(sent.headers[CACHE_CONTROL], NO_STORE);
        }
    }

    /// Which session a request names as the one showing the image.
    #[derive(Clone, Copy)]
    enum Shown {
        Own,
        Another,
        Unsaved,
        Malformed,
    }

    #[test_case(Shown::Own, true, StatusCode::OK; "its_own_session")]
    #[test_case(Shown::Another, true, StatusCode::OK; "another_session_falls_back_to_every_session")]
    #[test_case(Shown::Unsaved, true, StatusCode::OK; "an_unsaved_session_falls_back")]
    #[test_case(Shown::Malformed, true, StatusCode::OK; "a_malformed_session_falls_back")]
    #[test_case(Shown::Own, false, StatusCode::NOT_FOUND; "a_hidden_session_grants_nothing")]
    #[test_case(Shown::Another, false, StatusCode::NOT_FOUND; "a_visible_session_grants_nothing_it_lacks")]
    fn media_looks_first_in_the_session_that_shows_it(
        shown: Shown,
        own_visible: bool,
        status: StatusCode,
    ) {
        let (server, host) = TestServer::start_restricted();
        let saved_image = |bytes: &[u8]| {
            let media = MediaStore::new(&server.state_dir).put(bytes).unwrap();
            let path = format!("{SELF_PREFIX}{PREFIX}{}", media.sha256);
            let id = save(
                &server,
                ToolOutput::SavedImage {
                    path: SAVED_PATH.into(),
                    text: String::new(),
                    media: Some(media),
                    generated: None,
                },
            );
            (path, id)
        };
        let (path, own) = saved_image(PNG);
        let (_, another) = saved_image(VIDEO);
        host.show_only(if own_visible {
            vec![own, another]
        } else {
            vec![another]
        });
        let named = match shown {
            Shown::Own => own.to_string(),
            Shown::Another => another.to_string(),
            Shown::Unsaved => SessionId::generate().to_string(),
            Shown::Malformed => MALFORMED_SESSION.to_owned(),
        };

        let reply = server.send(
            Method::GET,
            &format!("{path}?{SESSION_FIELD}={named}"),
            |request| request.bearer_auth(server.device_token()),
        );

        assert_eq!(reply.status, status);
    }

    fn break_session_listing(server: &TestServer) {
        rusqlite::Connection::open(server.state_dir.path().join(SESSIONS_DB_FILE))
            .unwrap()
            .execute_batch(
                "PRAGMA ignore_check_constraints = ON;
                 INSERT INTO sessions (id, format_version, title, cwd, model, created_at,
                     updated_at, token_usage, metadata)
                 SELECT x'', format_version, title, cwd, model, created_at, updated_at,
                     token_usage, metadata FROM sessions;",
            )
            .unwrap();
    }

    #[test_case(HTML, FRAME_TICKET; "html")]
    #[test_case(SVG, SVG_FRAME_TICKET; "svg")]
    fn frame_requests_can_skip_listing_all_sessions(body: &str, minting: &str) {
        let server = TestServer::start();
        let media = MediaStore::new(&server.state_dir)
            .put(body.as_bytes())
            .unwrap();
        let path = format!("{SELF_PREFIX}{PREFIX}{}", media.sha256);
        let id = save(&server, rendered(media));
        let hint = format!("{SESSION_FIELD}={id}");
        break_session_listing(&server);

        let minting = format!("{minting}?{hint}");
        let url = ticket(&server, &path, &minting, &server.device_token());
        assert!(!url.contains(&format!("{SESSION_FIELD}=")));
        let reply = server.send(Method::GET, &format!("{url}&{hint}"), |request| request);
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, body);
    }

    #[test_case("bytes=0-3", StatusCode::PARTIAL_CONTENT, "<!do"; "closed")]
    #[test_case("bytes=-5", StatusCode::PARTIAL_CONTENT, "</h1>"; "suffix")]
    #[test_case("bytes=999-", StatusCode::RANGE_NOT_SATISFIABLE, ""; "past_end")]
    #[test_case("bytes=0-1,3-4", StatusCode::RANGE_NOT_SATISFIABLE, ""; "multipart_refused")]
    fn media_byte_ranges(range: &str, status: StatusCode, body: &str) {
        let server = TestServer::start();
        let path = seeded(&server, HTML.as_bytes());
        let reply = server.send(Method::GET, &path, |request| {
            request
                .bearer_auth(server.device_token())
                .header(RANGE, range)
        });
        assert_eq!(reply.status, status);
        assert_eq!(reply.body, body);
        assert!(reply.headers.contains_key(CONTENT_RANGE));
        assert_eq!(reply.headers[ACCEPT_RANGES], BYTE_RANGES);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
    }

    #[test_case(false; "direct_output")]
    #[test_case(true; "hosted_code_output")]
    fn frame_ticket_opens_one_sandboxed_document(hosted: bool) {
        let server = TestServer::start();
        let path = seeded_with(&server, HTML.as_bytes(), |output| {
            if hosted {
                ToolOutput::Code(CodeOutput {
                    calls: vec![CodeCall {
                        hosted: Some(Box::new(HostedResult {
                            output: Some(output),
                            ..HostedResult::default()
                        })),
                        ..CodeCall::default()
                    }],
                    ..CodeOutput::default()
                })
            } else {
                output
            }
        });
        let refused = server.send(Method::POST, &format!("{path}/{FRAME_TICKET}"), |request| {
            request
        });
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        let url = ticket(&server, &path, FRAME_TICKET, &server.device_token());
        let reply = server.send_without_origin(Method::GET, &url, |request| request);
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, HTML);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], FRAME_CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        assert_eq!(reply.headers[CONTENT_TYPE], "text/html; charset=utf-8");
        let reused = server.send(Method::GET, &url, |request| request);
        assert_eq!(reused.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reused.headers[CONTENT_SECURITY_POLICY], CSP);
    }

    #[test_case(Duration::ZERO, StatusCode::OK; "fresh")]
    #[test_case(TICKET_LIFETIME, StatusCode::UNAUTHORIZED; "expired")]
    fn frame_ticket_lifetime_is_thirty_seconds(age: Duration, expected: StatusCode) {
        let server = TestServer::start();
        let path = format!("{}/frame", framed(&seeded(&server, HTML.as_bytes())));
        let ticket = server
            .server
            .auth
            .mint_workbench_ticket(path.clone(), Principal::Cli, Instant::now() - age)
            .unwrap();
        let reply = server.send(
            Method::GET,
            &format!("{path}?ticket={}", ticket.expose()),
            |request| request,
        );
        assert_eq!(reply.status, expected);
    }

    #[test_case("frame", ""; "frame_missing")]
    #[test_case("frame", "?ticket=invalid"; "frame_invalid")]
    #[test_case("svg-frame", ""; "svg_frame_missing")]
    #[test_case("svg-frame", "?ticket=invalid"; "svg_frame_invalid")]
    #[test_case("play", ""; "play_missing")]
    #[test_case("play", "?ticket=invalid"; "play_invalid")]
    fn ticketed_routes_reject_bad_tickets(route: &str, query: &str) {
        let server = TestServer::start();
        let path = framed(&seeded(&server, HTML.as_bytes()));
        let reply = server.send(Method::GET, &format!("{path}/{route}{query}"), |request| {
            request
        });
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    #[test_case(false; "another_page")]
    #[test_case(true; "signed_out")]
    fn frame_tickets_are_scoped_and_revocable(revoke: bool) {
        let server = TestServer::start();
        let path = seeded(&server, HTML.as_bytes());
        let token = server.device_token();
        let mut url = ticket(&server, &path, FRAME_TICKET, &token);
        if revoke {
            server.sign_out(&server.device_id(&token));
        } else {
            let other = MediaHash::of(SVG.as_bytes());
            url = url.replacen(
                &framed(&path),
                &format!("{SELF_FRAME_PREFIX}{PREFIX}{other}"),
                1,
            );
        }
        assert_eq!(
            server.send(Method::GET, &url, |request| request).status,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test_case(false; "unreferenced")]
    #[test_case(true; "saved_image_is_not_a_render")]
    fn frame_tickets_only_publish_html_render_outputs(referenced: bool) {
        let server = TestServer::start();
        let path = if referenced {
            saved(&server, HTML.as_bytes())
        } else {
            let media = MediaStore::new(&server.state_dir)
                .put(HTML.as_bytes())
                .unwrap();
            format!("{SELF_PREFIX}{PREFIX}{}", media.sha256)
        };
        let reply = server.send(Method::POST, &format!("{path}/{FRAME_TICKET}"), |request| {
            request.bearer_auth(server.device_token())
        });
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    /// A session hands its clients a rendered page before its writer stores the call, so a
    /// viewer that opens the page at once asks for a ticket the database cannot grant yet.
    #[test_case(false; "without_a_hint")]
    #[test_case(true; "the_hinted_save_precedes_a_global_search")]
    fn a_frame_ticket_waits_for_the_queued_save_that_renders_the_page(hinted: bool) {
        let server = TestServer::start();
        let media = MediaStore::new(&server.state_dir)
            .put(HTML.as_bytes())
            .unwrap();
        let path = html_render::url(&media);
        let mut session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();
        push(&mut session, call_turn(CALL, html_render::NAME));
        session.insert_tool_output(
            CALL.into(),
            ToolOutput::HtmlRender {
                bytes: media.bytes,
                media,
                title: None,
                display: RenderDisplay::Artifact,
            },
        );
        let token = server.device_token();
        let writer = SessionWriter::shared(&server.state_dir);
        let mut path = format!("{path}/{FRAME_TICKET}");
        if hinted {
            break_session_listing(&server);
            path.push_str(&format!("?{SESSION_FIELD}={}", session.id));
        }
        let pause = writer.pause();
        writer.send(Arc::new(session));
        let (replied, reply) = flume::bounded(1);
        let reply = thread::scope(|scope| {
            scope.spawn(|| {
                let reply = server.send(Method::POST, &path, |request| request.bearer_auth(&token));
                replied.send(reply).unwrap();
            });
            let answered_first = Selector::new()
                .recv(pause.passes(), |_| None)
                .recv(&reply, |reply| reply.ok())
                .wait();
            drop(pause);
            answered_first.unwrap_or_else(|| reply.recv().unwrap())
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    /// Requests for a hash no session names wait for the paused writer on one shared notice,
    /// holding no database connection or worker, so a request for a named file still answers.
    #[test]
    fn requests_waiting_for_the_writer_hold_up_no_other_request() {
        let server = TestServer::start();
        let known = seeded(&server, HTML.as_bytes());
        let unnamed = unnamed_svg(&server);
        let writer = SessionWriter::shared(&server.state_dir);
        let pause = writer.pause();
        let download = |path: &str| {
            server
                .send(Method::GET, path, |request| {
                    request.bearer_auth(server.device_token())
                })
                .status
        };

        thread::scope(|scope| {
            let waiting: Vec<_> = (0..WAITING_REQUESTS)
                .map(|_| scope.spawn(|| download(&unnamed)))
                .collect();
            for _ in 0..WAITING_REQUESTS {
                pause.passes().recv().unwrap();
            }
            assert_eq!(download(&known), StatusCode::OK);
            assert_eq!(writer.passes_waiting(), 1);
            drop(pause);
            for request in waiting {
                assert_eq!(request.join().unwrap(), StatusCode::NOT_FOUND);
            }
        });
    }

    /// A newer session row that names the hash as a draft image but cannot be loaded, ahead of the
    /// session that shows it.
    #[test]
    fn an_unreadable_session_leaves_media_another_session_shows_open() {
        let server = TestServer::start();
        let path = saved(&server, SVG.as_bytes());
        let hash = path.rsplit('/').next().unwrap();
        rusqlite::Connection::open(server.state_dir.path().join(SESSIONS_DB_FILE))
            .unwrap()
            .execute(
                "INSERT INTO sessions (id, format_version, title, cwd, model, created_at, \
                 updated_at, token_usage, metadata) SELECT randomblob(16), format_version, title, \
                 cwd, model, created_at, updated_at + 1, token_usage, json_set(metadata, \
                 '$.input_draft_images', json_array(json_object('type', 'media', 'media_type', \
                 'image/svg+xml', 'sha256', ?1, 'bytes', 1))) FROM sessions",
                [hash],
            )
            .unwrap();

        let reply = server.send(Method::GET, &path, |request| {
            request.bearer_auth(server.device_token())
        });

        assert_eq!(reply.status, StatusCode::OK, "{UNREADABLE_SESSION_CLOSED}");
    }

    #[test]
    fn a_request_past_the_waiting_bound_answers_from_what_is_stored() {
        let server = TestServer::start();
        seeded(&server, HTML.as_bytes());
        let unnamed = unnamed_svg(&server);
        let writer = SessionWriter::shared(&server.state_dir);
        let pause = writer.pause();
        let _waiting = QUEUED_SAVES_ADMISSION
            .try_acquire_many(QUEUED_SAVES_WAITERS as u32)
            .unwrap();

        let reply = server.send(Method::GET, &unnamed, |request| {
            request.bearer_auth(server.device_token())
        });

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert!(pause.passes().is_empty(), "{PAST_BOUND_WAITED}");
    }

    /// A stored SVG no session names.
    fn unnamed_svg(server: &TestServer) -> String {
        let hash = MediaStore::new(&server.state_dir)
            .put(SVG.as_bytes())
            .unwrap()
            .sha256;
        format!("{SELF_PREFIX}{PREFIX}{hash}")
    }

    /// What a running `code` call published, which no save names until the call ends.
    struct Running {
        session: SessionId,
        live: LiveMedia,
        path: String,
    }

    impl Running {
        /// A saved session whose running call has shown its clients `output` of `bytes`.
        fn start(
            server: &TestServer,
            bytes: &[u8],
            output: impl FnOnce(StoredMedia) -> ToolOutput,
        ) -> Self {
            let media = MediaStore::new(&server.state_dir).put(bytes).unwrap();
            let path = format!("{SELF_PREFIX}{PREFIX}{}", media.sha256);
            let session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
            SessionDatabase::open_state(&server.state_dir)
                .unwrap()
                .save(&session, None)
                .unwrap();
            let live = LiveMedia::new(server.state_dir.clone(), session.id);
            live.observe(&envelope(AgentEvent::CodeProgress(Box::new(
                CodeProgressEvent {
                    id: CALL.into(),
                    index: 0,
                    call: CodeCall {
                        status: CodeCallStatus::Success,
                        hosted: Some(Box::new(HostedResult {
                            output: Some(output(media)),
                            ..HostedResult::default()
                        })),
                        ..CodeCall::default()
                    },
                },
            ))));
            Self {
                session: session.id,
                live,
                path,
            }
        }

        fn page(server: &TestServer) -> Self {
            Self::start(server, HTML.as_bytes(), |media| ToolOutput::HtmlRender {
                bytes: media.bytes,
                media,
                title: None,
                display: RenderDisplay::Artifact,
            })
        }
    }

    fn envelope(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id: 0,
            task: None,
        }
    }

    enum Publisher {
        Visible,
        Hidden,
        Deleted,
    }

    /// A page a snippet rendered reaches the session's clients while the snippet still runs:
    /// the session's grant opens it then, for a caller that may see that session while it is
    /// still saved.
    #[test_case(Publisher::Visible, StatusCode::OK; "its_own_visible_session")]
    #[test_case(Publisher::Hidden, StatusCode::NOT_FOUND; "a_session_the_caller_may_not_see")]
    #[test_case(Publisher::Deleted, StatusCode::NOT_FOUND; "a_deleted_session")]
    fn a_running_call_opens_the_page_it_rendered(publisher: Publisher, status: StatusCode) {
        let (server, host) = TestServer::start_restricted();
        let running = Running::page(&server);
        let bystander = save(&server, ToolOutput::Plain(String::new().into()));
        match publisher {
            Publisher::Visible => host.show_only([running.session, bystander]),
            Publisher::Hidden => host.show_only([bystander]),
            Publisher::Deleted => {
                host.show_only([running.session, bystander]);
                SessionDatabase::open_state(&server.state_dir)
                    .unwrap()
                    .delete(running.session, None)
                    .unwrap();
            }
        }

        let reply = server.send(
            Method::POST,
            &format!("{}/{FRAME_TICKET}", running.path),
            |request| request.bearer_auth(server.device_token()),
        );

        assert_eq!(reply.status, status, "{}", reply.body);
        if status == StatusCode::OK {
            let url: Value = serde_json::from_str(&reply.body).unwrap();
            let page = server.send_without_origin(Method::GET, url["url"].as_str().unwrap(), |r| r);
            assert_eq!(page.body, HTML);
        }
    }

    #[test_case(AgentEvent::ToolDone(Box::new(ToolDoneEvent::success(CALL.into(), Arc::from("code"), String::new()))); "its_result_arrives")]
    #[test_case(AgentEvent::Error { message: String::new() }; "its_run_ends")]
    fn a_settled_calls_page_needs_its_saved_result(settled: AgentEvent) {
        let server = TestServer::start();
        let running = Running::page(&server);

        running.live.observe(&envelope(settled));

        let reply = server.send(
            Method::POST,
            &format!("{}/{FRAME_TICKET}", running.path),
            |request| request.bearer_auth(server.device_token()),
        );
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    /// Images and drawings a snippet showed load as files while it runs. A saved file is never a
    /// page, even one of HTML.
    #[test_case(PNG, "", StatusCode::OK; "an_image_as_its_bytes")]
    #[test_case(HTML.as_bytes(), "", StatusCode::OK; "html_as_its_bytes")]
    #[test_case(HTML.as_bytes(), FRAME_TICKET, StatusCode::NOT_FOUND; "html_never_as_a_page")]
    fn a_running_calls_saved_file_opens_as_a_file(bytes: &[u8], route: &str, status: StatusCode) {
        let server = TestServer::start();
        let running = Running::start(&server, bytes, |media| ToolOutput::SavedImage {
            path: SAVED_PATH.into(),
            text: String::new(),
            media: Some(media),
            generated: None,
        });
        let (method, path) = if route.is_empty() {
            (Method::GET, running.path.clone())
        } else {
            (Method::POST, format!("{}/{route}", running.path))
        };

        let reply = server.send(method, &path, |request| {
            request.bearer_auth(server.device_token())
        });

        assert_eq!(reply.status, status);
    }

    /// A hash a visible session's call only names in its input is no reference to the file a
    /// hidden session holds, while the call runs or once its result is saved. What the call
    /// produced still loads.
    #[test_case(false; "while_the_call_runs")]
    #[test_case(true; "once_its_result_is_saved")]
    fn a_hash_a_call_only_names_opens_nothing(saved: bool) {
        let (server, host) = TestServer::start_restricted();
        let store = MediaStore::new(&server.state_dir);
        let secret = store.put(SECRET).unwrap();
        save(
            &server,
            ToolOutput::SavedImage {
                path: SAVED_PATH.into(),
                text: String::new(),
                media: Some(secret.clone()),
                generated: None,
            },
        );
        let produced = store.put(PNG).unwrap();
        let call = CodeCall {
            input: json!({ "sha256": secret.sha256 }),
            status: CodeCallStatus::Success,
            hosted: Some(Box::new(HostedResult {
                output: Some(ToolOutput::SavedImage {
                    path: SAVED_PATH.into(),
                    text: String::new(),
                    media: Some(produced.clone()),
                    generated: None,
                }),
                ..HostedResult::default()
            })),
            ..CodeCall::default()
        };
        let mut session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
        let live = LiveMedia::new(server.state_dir.clone(), session.id);
        if saved {
            push(&mut session, call_turn(CALL, CODE_TOOL));
            session.insert_tool_output(
                CALL.into(),
                ToolOutput::Code(CodeOutput {
                    calls: vec![call],
                    ..CodeOutput::default()
                }),
            );
        } else {
            live.observe(&envelope(AgentEvent::CodeProgress(Box::new(
                CodeProgressEvent {
                    id: CALL.into(),
                    index: 0,
                    call,
                },
            ))));
        }
        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();
        host.show_only([session.id]);
        let download = |media: &StoredMedia| {
            server
                .send(
                    Method::GET,
                    &format!(
                        "{SELF_PREFIX}{PREFIX}{}?{SESSION_FIELD}={}",
                        media.sha256, session.id
                    ),
                    |request| request.bearer_auth(server.device_token()),
                )
                .status
        };

        assert_eq!(download(&secret), StatusCode::NOT_FOUND);
        assert_eq!(download(&produced), StatusCode::OK);
    }

    fn message(role: Role, content: ContentBlock) -> Message {
        Message {
            role,
            content: vec![content],
            ..Message::default()
        }
    }

    /// A turn whose model called `tool` as `call` and got its result.
    fn call_turn(call: &str, tool: &str) -> Vec<Message> {
        vec![
            message(
                Role::User,
                ContentBlock::Text {
                    text: String::new(),
                },
            ),
            message(
                Role::Assistant,
                ContentBlock::ToolUse {
                    id: call.into(),
                    name: tool.into(),
                    input: json!({}),
                    thought_signature: None,
                },
            ),
            message(
                Role::User,
                ContentBlock::ToolResult {
                    tool_use_id: call.into(),
                    content: String::new(),
                    is_error: false,
                    output_ref: None,
                },
            ),
        ]
    }

    /// What a fresh ticket for the page at `path` and a download of it answer.
    fn opened(server: &TestServer, path: &str) -> [StatusCode; 2] {
        [
            (Method::POST, format!("{path}/{FRAME_TICKET}")),
            (Method::GET, path.to_owned()),
        ]
        .map(|(method, route)| {
            server
                .send(method, &route, |request| {
                    request.bearer_auth(server.device_token())
                })
                .status
        })
    }

    fn rendered(media: StoredMedia) -> ToolOutput {
        ToolOutput::HtmlRender {
            bytes: media.bytes,
            media,
            title: None,
            display: RenderDisplay::Artifact,
        }
    }

    /// Stores `messages` in `session` as a chain of their own.
    fn push(session: &mut StoredSession, messages: Vec<Message>) {
        History::new(messages)
            .into_items()
            .into_iter()
            .for_each(|item| session.push_message(item));
    }

    /// A rewind keeps the turns it took back for its undo, and what they rendered stays theirs:
    /// neither a fresh ticket nor a download opens it until the rewind is undone.
    #[test]
    fn a_rewound_turns_page_opens_again_only_once_the_rewind_is_undone() {
        let server = TestServer::start();
        let media = MediaStore::new(&server.state_dir)
            .put(HTML.as_bytes())
            .unwrap();
        let path = html_render::url(&media);
        let mut session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
        push(&mut session, call_turn(CALL, html_render::NAME));
        session.insert_tool_output(CALL.into(), rendered(media));
        let turn_head = session.messages().last().map(|item| item.id);
        let mut database = SessionDatabase::open_state(&server.state_dir).unwrap();
        let mut save_at = |head, pending_revert| {
            session.meta.history_head = head;
            session.meta.pending_revert = pending_revert;
            database.save(&session, None).unwrap();
        };
        save_at(turn_head, None);
        assert_eq!(opened(&server, &path), [StatusCode::OK; 2]);

        save_at(
            None,
            Some(PendingConversationRevert {
                original_head: turn_head,
                target_head: None,
                file_status: None,
            }),
        );
        assert_eq!(
            opened(&server, &path),
            [StatusCode::NOT_FOUND; 2],
            "{REWOUND_PAGE_OPENED}"
        );

        save_at(turn_head, None);
        assert_eq!(
            opened(&server, &path),
            [StatusCode::OK; 2],
            "{UNDONE_REWIND_CLOSED}"
        );
    }

    enum Seam {
        OneBranchGuessed,
        AbandonedBranchGuessed,
        AbandonedBranchRecorded,
    }

    /// A session compacted before seams were recorded joins its transcript by store order. Over a
    /// single branch that guess is the only one, and what the stretch before the summary rendered
    /// opens. Where the item stored before the summary is the tip of a branch a rewind left, what
    /// that branch rendered opens to neither a fresh ticket nor a download, unless compaction
    /// recorded the seam.
    #[test_case(Seam::OneBranchGuessed => [StatusCode::OK; 2]; "guessed_over_one_branch")]
    #[test_case(Seam::AbandonedBranchGuessed => [StatusCode::NOT_FOUND; 2]; "guessed_over_an_abandoned_branch")]
    #[test_case(Seam::AbandonedBranchRecorded => [StatusCode::OK; 2]; "recorded")]
    fn a_page_behind_a_compaction_opens_across_a_recorded_seam_or_one_branch(
        seam: Seam,
    ) -> [StatusCode; 2] {
        let server = TestServer::start();
        let media = MediaStore::new(&server.state_dir)
            .put(HTML.as_bytes())
            .unwrap();
        let path = html_render::url(&media);
        let mut session = StoredSession::new(MODEL, server.state_dir.path().to_str().unwrap());
        if !matches!(seam, Seam::OneBranchGuessed) {
            push(&mut session, call_turn(TASK_CALL, TASK_TOOL));
        }
        let mut branch = History::new(call_turn(CALL, html_render::NAME)).into_items();
        branch[0].parent_id = session.messages().first().map(|item| item.id);
        branch
            .into_iter()
            .for_each(|item| session.push_message(item));
        session.insert_tool_output(CALL.into(), rendered(media));
        let branch_tip = session.messages().last().map(|item| item.id);
        let mut compacted = History::new(vec![
            message(
                Role::User,
                ContentBlock::Text {
                    text: String::new(),
                },
            ),
            Message {
                is_compaction_summary: true,
                ..message(
                    Role::Assistant,
                    ContentBlock::Text {
                        text: String::new(),
                    },
                )
            },
        ])
        .into_items();
        if matches!(seam, Seam::AbandonedBranchRecorded) {
            compacted[0].supersedes = branch_tip;
        }
        session.meta.history_head = compacted.last().map(|item| item.id);
        compacted
            .into_iter()
            .for_each(|item| session.push_message(item));
        SessionDatabase::open_state(&server.state_dir)
            .unwrap()
            .save(&session, None)
            .unwrap();

        opened(&server, &path)
    }

    enum Child {
        Launched,
        CutOff,
        ForkedBeforeLaunch,
    }

    /// A child's result opens only when a turn the session stands at launched the child and the
    /// child's stored stream made the call. A child cut off before its stream was stored, and a
    /// fork taken before a legacy child's launch that copied its stream, open it to neither a
    /// fresh ticket nor a download, though the hidden session it came from shows it.
    #[test_case(Child::Launched => [StatusCode::OK; 2]; "a_child_the_session_launched")]
    #[test_case(Child::CutOff => [StatusCode::NOT_FOUND; 2]; "a_child_cut_off_before_its_stream_was_stored")]
    #[test_case(Child::ForkedBeforeLaunch => [StatusCode::NOT_FOUND; 2]; "a_fork_before_a_legacy_childs_launch")]
    fn a_childs_page_opens_only_from_a_launch_the_session_reaches(child: Child) -> [StatusCode; 2] {
        let (server, host) = TestServer::start_restricted();
        let media = MediaStore::new(&server.state_dir)
            .put(HTML.as_bytes())
            .unwrap();
        let path = html_render::url(&media);
        let cwd = server.state_dir.path().to_str().unwrap();
        let mut source = StoredSession::new(MODEL, cwd);
        push(&mut source, call_turn(TASK_CALL, TASK_TOOL));
        let stream = History::new(call_turn(CHILD_CALL, html_render::NAME)).into_items();
        source.set_subagent_history(TASK_CALL.into(), stream.clone(), None);
        source.insert_tool_output(CHILD_CALL.into(), rendered(media.clone()));
        let mut viewed = StoredSession::new(MODEL, cwd);
        match child {
            Child::Launched => {}
            Child::CutOff => push(&mut viewed, call_turn(TASK_CALL, TASK_TOOL)),
            Child::ForkedBeforeLaunch => {
                push(&mut viewed, call_turn(CALL, html_render::NAME));
                viewed.set_subagent_history(TASK_CALL.into(), stream, None);
            }
        }
        viewed.insert_tool_output(CHILD_CALL.into(), rendered(media));
        let mut database = SessionDatabase::open_state(&server.state_dir).unwrap();
        database.save(&source, None).unwrap();
        database.save(&viewed, None).unwrap();
        host.show_only([match child {
            Child::Launched => source.id,
            Child::CutOff | Child::ForkedBeforeLaunch => viewed.id,
        }]);

        opened(&server, &path)
    }

    #[test]
    fn svg_frame_ticket_opens_one_styled_document() {
        let server = TestServer::start();
        let path = saved(&server, STYLED_SVG.as_bytes());
        let refused = server.send(
            Method::POST,
            &format!("{path}/{SVG_FRAME_TICKET}"),
            |request| request,
        );
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        let url = ticket(&server, &path, SVG_FRAME_TICKET, &server.device_token());
        let reply = server.send_without_origin(Method::GET, &url, |request| request);
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, STYLED_SVG);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], SVG_FRAME_CSP);
        assert_eq!(reply.headers[CONTENT_TYPE], SVG_KIND.0);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
        let spent = server.send(Method::GET, &url, |request| request);
        assert_eq!(spent.status, StatusCode::UNAUTHORIZED);
        assert_eq!(spent.headers[CONTENT_SECURITY_POLICY], CSP);
    }

    #[test_case(HTML.as_bytes(); "html")]
    #[test_case(VIDEO; "video")]
    fn svg_frames_open_only_svg(bytes: &[u8]) {
        let server = TestServer::start();
        let path = seeded(&server, bytes);
        let reply = server.send(
            Method::POST,
            &format!("{path}/{SVG_FRAME_TICKET}"),
            |request| request.bearer_auth(server.device_token()),
        );
        assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(reply.body, NOT_SVG);
    }

    #[test]
    fn svg_is_never_an_html_frame() {
        let server = TestServer::start();
        let path = seeded(&server, SVG.as_bytes());
        let reply = server.send(Method::POST, &format!("{path}/{FRAME_TICKET}"), |request| {
            request.bearer_auth(server.device_token())
        });
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    /// A published SVG is a file, so not even bytes that read as HTML open it as a page.
    #[test_case(STYLED_SVG.as_bytes(), SVG_FRAME_TICKET, StatusCode::OK; "as_an_svg_frame")]
    #[test_case(HTML.as_bytes(), FRAME_TICKET, StatusCode::NOT_FOUND; "never_as_an_html_frame")]
    fn a_published_svg_opens_only_as_an_svg_frame(bytes: &[u8], minting: &str, status: StatusCode) {
        let server = TestServer::start();
        let media = MediaStore::new(&server.state_dir).put(bytes).unwrap();
        let path = html_render::url(&media);
        save(
            &server,
            ToolOutput::SvgRender {
                bytes: media.bytes,
                media,
                title: None,
                display: RenderDisplay::Inline,
                view_box: VIEW_BOX,
            },
        );
        let reply = server.send(Method::POST, &format!("{path}/{minting}"), |request| {
            request.bearer_auth(server.device_token())
        });
        assert_eq!(reply.status, status);
    }

    #[test_case(HTML.as_bytes(), FRAME_TICKET, "/frame?", "/svg-frame?"; "html_frame_ticket_opens_no_svg_frame")]
    #[test_case(SVG.as_bytes(), SVG_FRAME_TICKET, "/svg-frame?", "/play?"; "svg_frame_ticket_plays_nothing")]
    #[test_case(VIDEO, PLAY_TICKET, "/play?", "/svg-frame?"; "play_ticket_opens_no_frame")]
    fn tickets_never_stand_in_for_each_other(
        bytes: &[u8],
        minting: &str,
        issued: &str,
        presented: &str,
    ) {
        let server = TestServer::start();
        let path = seeded(&server, bytes);
        let url = ticket(&server, &path, minting, &server.device_token());
        let reply = server.send(
            Method::GET,
            &url.replacen(issued, presented, 1),
            |request| request,
        );
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn play_ticket_says_when_it_expires() {
        let server = TestServer::start();
        let path = saved(&server, VIDEO);
        let refused = server.send(Method::POST, &format!("{path}/{PLAY_TICKET}"), |request| {
            request
        });
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        let earliest = Timestamp::now()
            .checked_add(PLAYBACK_TICKET_LIFETIME)
            .unwrap();
        let reply = ticket_reply(&server, &path, PLAY_TICKET, &server.device_token());
        let latest = Timestamp::now()
            .checked_add(PLAYBACK_TICKET_LIFETIME)
            .unwrap();
        let expires_at: Timestamp = reply["expiresAt"].as_str().unwrap().parse().unwrap();
        assert!(
            reply["url"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{}/play?ticket=", framed(&path)))
        );
        assert!((earliest..=latest).contains(&expires_at), "{expires_at}");
    }

    #[test_case(Duration::ZERO, StatusCode::OK; "fresh")]
    #[test_case(PLAYBACK_TICKET_LIFETIME, StatusCode::UNAUTHORIZED; "expired")]
    fn play_ticket_works_until_it_expires(age: Duration, expected: StatusCode) {
        let server = TestServer::start();
        let path = format!("{}/play", framed(&saved(&server, VIDEO)));
        let ticket = server
            .server
            .auth
            .mint_playback_ticket(path.clone(), Principal::Cli, Instant::now() - age)
            .unwrap();
        let reply = server.send_without_origin(
            Method::GET,
            &format!("{path}?ticket={}", ticket.expose()),
            |request| request,
        );
        assert_eq!(reply.status, expected);
    }

    #[test_case(VIDEO, VIDEO_TYPE; "video")]
    #[test_case(AUDIO, AUDIO_TYPE; "audio")]
    fn play_ticket_serves_every_seek_and_head(bytes: &[u8], mime: &str) {
        let server = TestServer::start();
        let path = saved(&server, bytes);
        let url = ticket(&server, &path, PLAY_TICKET, &server.device_token());
        let whole = bytes.len().to_string();
        let tail = &bytes[bytes.len() - 4..];
        for (method, range, status, body, length) in [
            (Method::HEAD, None, StatusCode::OK, &[][..], whole.as_str()),
            (
                Method::GET,
                Some("bytes=0-3"),
                StatusCode::PARTIAL_CONTENT,
                &bytes[..4],
                "4",
            ),
            (
                Method::GET,
                Some("bytes=-4"),
                StatusCode::PARTIAL_CONTENT,
                tail,
                "4",
            ),
            (Method::GET, None, StatusCode::OK, bytes, whole.as_str()),
        ] {
            let reply = server.send_without_origin(method.clone(), &url, |request| match range {
                Some(range) => request.header(RANGE, range),
                None => request,
            });
            assert_eq!(reply.status, status, "{method} {range:?}");
            assert_eq!(reply.body.as_bytes(), body, "{method} {range:?}");
            assert_eq!(reply.headers[CONTENT_LENGTH], length, "{method} {range:?}");
            assert_eq!(reply.headers[CONTENT_TYPE], mime);
            assert_eq!(reply.headers[CACHE_CONTROL], PLAYBACK_CACHE);
            assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
            assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], CSP);
            assert_eq!(reply.headers[ACCEPT_RANGES], BYTE_RANGES);
        }
    }

    #[test_case(Change::AnotherHash, StatusCode::UNAUTHORIZED; "another_hash")]
    #[test_case(Change::OwnSignOut, StatusCode::UNAUTHORIZED; "its_device_signed_out")]
    #[test_case(Change::EverySignOut, StatusCode::UNAUTHORIZED; "every_device_signed_out")]
    #[test_case(Change::AnotherSignOut, StatusCode::OK; "another_device_signed_out")]
    fn play_tickets_are_scoped_to_one_hash_and_device(change: Change, status: StatusCode) {
        let server = TestServer::start();
        let path = saved(&server, VIDEO);
        let other_path = saved(&server, AUDIO);
        let token = server.device_token();
        let other_token = server.device_token();
        let mut url = ticket(&server, &path, PLAY_TICKET, &token);
        match change {
            Change::AnotherHash => url = url.replacen(&framed(&path), &framed(&other_path), 1),
            Change::OwnSignOut => server.sign_out(&server.device_id(&token)),
            Change::AnotherSignOut => server.sign_out(&server.device_id(&other_token)),
            Change::EverySignOut => {
                let reply = server.send(Method::DELETE, DEVICES_PATH, |request| {
                    request.bearer_auth(&other_token)
                });
                assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
            }
        }
        assert_eq!(
            server
                .send_without_origin(Method::GET, &url, |request| request)
                .status,
            status
        );
    }

    #[test_case(HTML.as_bytes(); "html")]
    #[test_case(SVG.as_bytes(); "svg")]
    #[test_case(PNG; "image")]
    fn play_refuses_what_is_not_audio_or_video(bytes: &[u8]) {
        let server = TestServer::start();
        let path = saved(&server, bytes);
        let minted = server.send(Method::POST, &format!("{path}/{PLAY_TICKET}"), |request| {
            request.bearer_auth(server.device_token())
        });
        assert_eq!(minted.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(minted.body, NOT_PLAYABLE);
        let play = format!("{}/play", framed(&path));
        let ticket = server
            .server
            .auth
            .mint_playback_ticket(play.clone(), Principal::Cli, Instant::now())
            .unwrap();
        let played = server.send(
            Method::GET,
            &format!("{play}?ticket={}", ticket.expose()),
            |request| request,
        );
        assert_eq!(played.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(played.body, NOT_PLAYABLE);
    }

    #[test_case(false, false; "stored_frame")]
    #[test_case(false, true; "stored_play")]
    #[test_case(true, false; "file_frame")]
    #[test_case(true, true; "file_play")]
    fn media_ticket_urls_keep_the_instance_without_changing_scope(file: bool, play: bool) {
        let server = TestServer::start();
        let scope = if file {
            file_scope(
                SELF_FRAME_PREFIX,
                if play {
                    workbench::PLAY_PATH
                } else {
                    workbench::SVG_FRAME_PATH
                },
                FIXTURE_WORKTREE,
                FIXTURE_VIDEO,
            )
        } else {
            Delivery::Play.path(SELF_FRAME_PREFIX, &MediaHash::of(FIXTURE_BYTES))
        };
        let auth = &server.server.auth;
        let url = if play {
            play_ticket_reply(auth, scope.clone(), Principal::Cli, Some(FIXTURE_INSTANCE))
                .unwrap()
                .url
        } else {
            frame_ticket_reply(auth, scope.clone(), Principal::Cli, Some(FIXTURE_INSTANCE))
                .unwrap()
                .url
        };
        assert!(url.starts_with(&scope));
        let query: Vec<_> =
            form_urlencoded::parse(url.split_once('?').unwrap().1.as_bytes()).collect();
        let ticket = &query.iter().find(|(key, _)| key == TICKET_FIELD).unwrap().1;
        assert!(url.ends_with(&format!(
            "{TICKET_FIELD}={ticket}&{INSTANCE_FIELD}={ENCODED_INSTANCE}"
        )));
        assert_eq!(
            query
                .iter()
                .find(|(key, _)| key == INSTANCE_FIELD)
                .unwrap()
                .1,
            FIXTURE_INSTANCE
        );
        if play {
            assert!(
                auth.admit_playback_ticket(ticket, &scope, Instant::now())
                    .is_some()
            );
        } else {
            assert!(
                auth.redeem_workbench_ticket(ticket, &scope, Instant::now())
                    .is_some()
            );
        }
    }

    fn fixture_replies(fixture: &str) -> Value {
        let hash = MediaHash::of(FIXTURE_BYTES);
        let expires_at = Timestamp::from_second(FIXTURE_EXPIRY).unwrap();
        let play = |scope: String| PlayTicketReply {
            url: ticketed(&scope, FIXTURE_TICKET, None),
            expires_at,
        };
        let frame = |scope: String| FrameTicketReply {
            url: ticketed(&scope, FIXTURE_TICKET, None),
        };
        match fixture {
            FRAME_FIXTURE => json!(frame(Delivery::Html.path(SELF_FRAME_PREFIX, &hash))),
            PLAY_FIXTURE => json!([
                play(Delivery::Play.path(SELF_FRAME_PREFIX, &hash)),
                play(workbench::play_scope(
                    SELF_FRAME_PREFIX,
                    FIXTURE_WORKTREE,
                    FIXTURE_VIDEO,
                    None
                )),
                play(workbench::play_scope(
                    SELF_FRAME_PREFIX,
                    FIXTURE_WORKTREE,
                    FIXTURE_VIDEO,
                    Some(FIXTURE_VERSION)
                )),
            ]),
            DOWNLOAD_FIXTURE => json!([FIXTURE_VIDEO, FIXTURE_FOLDER, WHOLE_WORKTREE].map(
                |path| play(file_scope(
                    SELF_FRAME_PREFIX,
                    workbench::DOWNLOAD_PATH,
                    FIXTURE_WORKTREE,
                    path,
                ))
            )),
            _ => json!([
                frame(Delivery::Svg.path(SELF_FRAME_PREFIX, &hash)),
                frame(file_scope(
                    SELF_FRAME_PREFIX,
                    workbench::SVG_FRAME_PATH,
                    FIXTURE_WORKTREE,
                    FIXTURE_SVG,
                )),
            ]),
        }
    }

    #[test_case(FRAME_FIXTURE; "frame_ticket")]
    #[test_case(PLAY_FIXTURE; "play_ticket")]
    #[test_case(SVG_FRAME_FIXTURE; "svg_frame_ticket")]
    #[test_case(DOWNLOAD_FIXTURE; "download_ticket")]
    fn ticket_wire_fixtures(fixture: &str) {
        let rendered = format!(
            "{}\n",
            serde_json::to_string_pretty(&fixture_replies(fixture)).unwrap()
        );
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture);
        if std::env::var_os("UPDATE_MEDIA_FIXTURES").is_some() {
            fs::write(&path, &rendered).unwrap();
        }
        assert_eq!(fs::read_to_string(path).unwrap(), rendered);
    }
}
