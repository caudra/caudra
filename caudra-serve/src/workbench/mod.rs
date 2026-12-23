mod board;
mod caudra;
mod compare;
mod conflict;
mod diffs;
mod download;
mod drawing;
mod files;
mod git;
mod graphs;
pub(crate) mod intel;
mod merges;
mod overview;
pub(crate) mod page;
mod pdfs;
mod preview;
mod replace;
pub(crate) mod sheets;
mod streams;
#[cfg(test)]
mod tests;
mod typst;
mod upload;

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::DefaultBodyLimit;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use caudra_agent::code::graph::protocol::{Focus, Paths, Queue, Rows, Search};
use caudra_agent::code::sheet::MAX_ENGINE_BYTES;
use caudra_config::LinkService;
use caudra_files::fs::confined::{self, MAX_DRAWING_BYTES, MAX_FILE_BYTES, Root};
use caudra_files::fs::read::SaveError;
use caudra_files::fs::watch::Reach;
use caudra_files::scm::ops::{OpsError, Refusal};
use caudra_files::scm::repo::ScmError;
use http::StatusCode;
use serde::Serialize;
use url::form_urlencoded;

use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::projects::{Change, ProjectError, Projects};
use crate::removals::{Access, Using};
use crate::terminal::TERMINALS_OFF;
use crate::websocket;

#[cfg(test)]
pub(crate) use caudra::CONFIG_NEEDS_TERMINAL;
pub(crate) use caudra::CaudraDirs;
pub(crate) use diffs::Diffs;
#[cfg(test)]
pub(crate) use files::play_scope;
pub(crate) use files::{BINARY_HEADER, HASH_HEADER};
pub(crate) use git::RemoteRef;
pub(crate) use merges::Merges;
#[cfg(all(test, unix))]
pub(crate) use streams::PROTOCOL;
pub(crate) use typst::TYPST_HEAD_HEADER;

pub(crate) const PLAY_PATH: &str = "/worktrees/{id}/play";
pub(crate) const SVG_FRAME_PATH: &str = "/worktrees/{id}/svg-frame";
pub(crate) const DOWNLOAD_PATH: &str = "/worktrees/{id}/download";
pub(crate) const PUBLISH_PATH: &str = "/worktrees/{id}/git/publish";
pub(crate) const TEMPLATES_PATH: &str = "/worktrees/{id}/change-request-templates";
pub(crate) const OVERVIEW_PATH: &str = "/overview";
/// Where a viewer asks for a drawing's slides as a PDF or PNGs.
pub(crate) const DRAWING_EXPORT_PATH: &str = "/worktrees/{id}/drawing/export";
/// Where a viewer sends `.xlsx` bytes it holds to have them in the engine's encoding.
pub(crate) const SHEET_CONVERT_PATH: &str = "/sheet/convert";
/// Where a viewer sends two PDFs it holds, such as the sides of a diff, to learn what changed.
pub(crate) const PDF_DIFF_PATH: &str = "/pdf/diff";
const PLAY_TICKET_PATH: &str = "/worktrees/{id}/play-ticket";
pub(crate) const STREAM_TICKET_PATH: &str = "/worktrees/{id}/{stream}/ticket";
const SVG_FRAME_TICKET_PATH: &str = "/worktrees/{id}/svg-frame-ticket";
const DOWNLOAD_TICKET_PATH: &str = "/worktrees/{id}/download-ticket";
const ID_SEGMENT: &str = "{id}";
const PATH_FIELD: &str = "path";
const BUSY: &str = "This worktree is busy or being removed; retry after the operation finishes";
const STOPPING: &str = "The server is stopping";
const NOT_FOUND: &str = "No file or folder is at this path";
/// Room for a whole file's text written as a JSON string, whose escapes may double it.
const BODY_LIMIT: usize = MAX_FILE_BYTES as usize * 2;
/// The most bytes JSON escapes one byte of text to, as `\u0001` does.
const ESCAPED_BYTE: usize = 6;
/// Room beside a file's text for the other fields of a request that writes it.
const WRITE_FIELDS: usize = 64 * 1024;
/// Room for any text a drawing may hold written as a JSON string, however much of it escapes.
const TEXT_BODY_LIMIT: usize = MAX_DRAWING_BYTES as usize * ESCAPED_BYTE + WRITE_FIELDS;
/// One byte past the largest file a bytes write takes, so the route refuses a larger body itself,
/// with its reason.
const BYTES_BODY_LIMIT: usize = MAX_DRAWING_BYTES as usize + 1;
/// The reason a merge refused with 409 gives when it stopped on conflicts.
const MERGE_CONFLICTS_REASON: &str = "conflicts";

#[derive(Debug, Clone)]
struct ApiError {
    status: StatusCode,
    message: String,
    reason: Option<&'static str>,
}

#[derive(Serialize)]
struct ErrorReply {
    error: String,
    /// What kind of refusal it is, for a client that acts on it rather than
    /// only showing the message.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

impl ApiError {
    fn new(status: StatusCode, message: impl ToString) -> Self {
        Self {
            status,
            message: message.to_string(),
            reason: None,
        }
    }

    fn bad(message: impl ToString) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorReply {
                error: self.message,
                reason: self.reason,
            }),
        )
            .into_response()
    }
}

impl From<confined::Error> for ApiError {
    fn from(error: confined::Error) -> Self {
        let status = match &error {
            confined::Error::Path | confined::Error::Escape => StatusCode::FORBIDDEN,
            confined::Error::Dangling => StatusCode::NOT_FOUND,
            confined::Error::Contained => StatusCode::BAD_REQUEST,
            confined::Error::TooLarge
            | confined::Error::DrawingTooLarge
            | confined::Error::UploadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            confined::Error::Binary => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            confined::Error::Save(SaveError::Stale(_)) => StatusCode::PRECONDITION_FAILED,
            #[cfg(unix)]
            confined::Error::Save(SaveError::Busy(_)) => StatusCode::SERVICE_UNAVAILABLE,
            confined::Error::Io(error) => match error.kind() {
                ErrorKind::NotFound => StatusCode::NOT_FOUND,
                ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty => StatusCode::CONFLICT,
                ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
                ErrorKind::StorageFull => StatusCode::INSUFFICIENT_STORAGE,
                ErrorKind::NotADirectory | ErrorKind::IsADirectory | ErrorKind::InvalidInput => {
                    StatusCode::BAD_REQUEST
                }
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        match error {
            confined::Error::Io(error) if error.kind() == ErrorKind::NotFound => {
                Self::new(status, NOT_FOUND)
            }
            error => Self::new(status, error),
        }
    }
}

impl From<StatusCode> for ApiError {
    fn from(status: StatusCode) -> Self {
        Self::new(status, status)
    }
}

impl From<ProjectError> for ApiError {
    fn from(error: ProjectError) -> Self {
        Self::new(error.status(), error.message())
    }
}

impl From<ScmError> for ApiError {
    fn from(error: ScmError) -> Self {
        let status = match error {
            ScmError::TooLarge
            | ScmError::ObjectTooLarge
            | ScmError::TooLargeToCompare
            | ScmError::TooManyMergeRegions
            | ScmError::MemoryLimit(_) => StatusCode::PAYLOAD_TOO_LARGE,
            ScmError::UnknownRef(_) | ScmError::UnknownCommit(_) | ScmError::NoSuchPath(_) => {
                StatusCode::NOT_FOUND
            }
            ScmError::InvalidRevision(_) | ScmError::NotAFolder(_) => StatusCode::BAD_REQUEST,
            ScmError::Busy => StatusCode::SERVICE_UNAVAILABLE,
            ScmError::Changed(_) => StatusCode::CONFLICT,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        };
        Self::new(status, error)
    }
}

impl From<OpsError> for ApiError {
    fn from(error: OpsError) -> Self {
        let status = match error.refusal() {
            Refusal::Invalid => StatusCode::BAD_REQUEST,
            Refusal::Missing => StatusCode::NOT_FOUND,
            Refusal::Conflict => StatusCode::CONFLICT,
            Refusal::Failed => StatusCode::UNPROCESSABLE_ENTITY,
        };
        match error {
            OpsError::Scm(error) => error.into(),
            OpsError::MergeConflicts => Self {
                reason: Some(MERGE_CONFLICTS_REASON),
                ..Self::new(status, error)
            },
            error => Self::new(status, error),
        }
    }
}

struct Admission {
    root: Root,
    _claim: Using,
    _change: Change,
}

async fn admit(
    state: Arc<NodeState>,
    id: String,
    access: Access,
    busy: StatusCode,
) -> Result<Admission, ApiError> {
    let change = state
        .projects
        .changing()
        .start()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, STOPPING))?;
    let removals = state.projects.removals();
    let writes = access == Access::Write;
    let root = spawn_blocking(move || worktree_root(&state, &id, writes))
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))??;
    let claim = removals
        .use_worktree(&root, access)
        .await
        .ok_or_else(|| ApiError::new(busy, BUSY))?;
    spawn_blocking(move || {
        Ok(Admission {
            root: Root::new(&root)?,
            _claim: claim,
            _change: change,
        })
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
}

/// The root of one of Caudra's directories by its id, else of the listed
/// worktree or project outside git `id`, else of the directory a terminal
/// opened a file in by that id, while the node serves terminals. Blocks.
fn worktree_root(state: &NodeState, id: &str, writes: bool) -> Result<PathBuf, ApiError> {
    if let Some(root) = caudra::parse(id) {
        return caudra::resolve(state, &root, writes);
    }
    match state.projects.browsable(id) {
        Ok((root, _)) => Ok(root),
        Err(error @ ProjectError::UnknownWorktree(_)) => match state.terminals.opened_root(id) {
            Some(_) if !state.serves(LinkService::Terminal) => {
                Err(ApiError::new(StatusCode::FORBIDDEN, TERMINALS_OFF))
            }
            Some(root) => Ok(root),
            None => Err(error.into()),
        },
        Err(error) => Err(error.into()),
    }
}

/// How much of worktree `id` a watch covers: the tree, but for a listed
/// project that holds the home folder, and for a directory outside every
/// checkout that a terminal opened a file in, which [`worktree_root`] finds
/// after Caudra's directories and the listed ones. Blocks.
fn watch_reach(state: &NodeState, id: &str) -> Reach {
    if caudra::parse(id).is_some() {
        return Reach::default();
    }
    match state.projects.browsable(id) {
        Ok((_, reach)) => reach,
        Err(ProjectError::UnknownWorktree(_)) => {
            state.terminals.opened_reach(id).unwrap_or_default()
        }
        Err(_) => Reach::default(),
    }
}

async fn run<T: Send + 'static>(
    state: Arc<NodeState>,
    id: String,
    access: Access,
    work: impl FnOnce(&Root, &Projects) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    run_busy_as(state, id, access, StatusCode::CONFLICT, work).await
}

/// [`run`] for reading work handed what tells it whether the request is gone, so a client that
/// leaves ends the git engine the work started.
async fn run_while_asked<T: Send + 'static>(
    state: Arc<NodeState>,
    id: String,
    work: impl FnOnce(&Root, &dyn Fn() -> bool) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let asked = Asked::default();
    let gone = Arc::clone(&asked.0);
    run(state, id, Access::Read, move |root, _| {
        work(root, &|| gone.load(Ordering::Relaxed))
    })
    .await
}

/// Lives as long as the request that holds it, and marks the request gone once dropped,
/// answered or not.
#[derive(Default)]
struct Asked(Arc<AtomicBool>);

impl Drop for Asked {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// [`run`], answering `busy` when the worktree is still busy after the wait.
async fn run_busy_as<T: Send + 'static>(
    state: Arc<NodeState>,
    id: String,
    access: Access,
    busy: StatusCode,
    work: impl FnOnce(&Root, &Projects) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let admission = admit(Arc::clone(&state), id, access, busy).await?;
    spawn_blocking(move || {
        let result = work(&admission.root, &state.projects);
        drop(admission);
        result
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
}

/// What the workbench reads of a worktree: its tree, git state, diffs,
/// previews and code intelligence. Each is user content and carries no
/// secret the server issues, so the node gzips them under the rule of
/// [`compressed`](crate::compression::compressed). Tickets, file and blob
/// bytes, and every change stay in [`routes`].
pub(crate) fn reads() -> Router<Arc<NodeState>> {
    Router::new()
        .route(OVERVIEW_PATH, get(overview::overview))
        .route("/worktrees/{id}/intel/status", get(intel::status))
        .route("/worktrees/{id}/intel/file", get(intel::file))
        .route("/worktrees/{id}/intel/document-symbols", get(intel::query))
        .route("/worktrees/{id}/intel/workspace-symbols", get(intel::query))
        .route("/worktrees/{id}/intel/definition", get(intel::query))
        .route("/worktrees/{id}/intel/references", get(intel::query))
        .route("/worktrees/{id}/intel/hover", get(intel::query))
        .route("/worktrees/{id}/intel/completion", get(intel::query))
        .route("/worktrees/{id}/caudra", get(caudra::mounts))
        .route("/worktrees/{id}/tree", get(files::tree))
        .route("/worktrees/{id}/quick-open", get(files::quick_open))
        .route("/worktrees/{id}/replace/preview", post(replace::preview))
        .route("/worktrees/{id}/git/status", get(git::status))
        .route("/worktrees/{id}/git/graph", get(git::graph))
        .route("/worktrees/{id}/git/origins", get(git::origins))
        .route("/worktrees/{id}/board", get(board::board))
        .route(
            "/worktrees/{id}/board/lane/create",
            post(board::create_lane),
        )
        .route(
            "/worktrees/{id}/board/lane/update",
            post(board::update_lane),
        )
        .route("/worktrees/{id}/board/lane/move", post(board::move_lane))
        .route(
            "/worktrees/{id}/board/lane/delete",
            post(board::delete_lane),
        )
        .route(
            "/worktrees/{id}/board/card/create",
            post(board::create_card),
        )
        .route(
            "/worktrees/{id}/board/card/update",
            post(board::update_card),
        )
        .route("/worktrees/{id}/board/card/move", post(board::move_card))
        .route(
            "/worktrees/{id}/board/card/delete",
            post(board::delete_card),
        )
        .route("/worktrees/{id}/board/card/bulk", post(board::change_cards))
        .route("/worktrees/{id}/board/card/link", post(board::link_session))
        .route(
            "/worktrees/{id}/board/card/unlink",
            post(board::unlink_session),
        )
        .route("/worktrees/{id}/board/card/ref/add", post(board::add_ref))
        .route(
            "/worktrees/{id}/board/card/ref/remove",
            post(board::remove_ref),
        )
        .route(
            "/worktrees/{id}/board/card/commits",
            get(board::card_commits),
        )
        .route("/worktrees/{id}/board/session", get(board::session_cards))
        .route("/worktrees/{id}/board/commit", get(board::commit_cards))
        .route("/worktrees/{id}/git/refs", get(git::refs))
        .route("/worktrees/{id}/git/stashes", get(git::stashes))
        .route("/worktrees/{id}/git/diff", get(git::diff))
        .route("/worktrees/{id}/git/summary", get(git::summary))
        .route("/worktrees/{id}/git/diff/preview", post(git::preview))
        .route("/worktrees/{id}/git/range", get(git::range))
        .route("/worktrees/{id}/git/compare", get(compare::compare))
        .route(
            "/worktrees/{id}/git/compare/conflict",
            get(compare::conflict_preview),
        )
        .route(
            "/worktrees/{id}/git/mergeability",
            get(compare::mergeability),
        )
        .route("/worktrees/{id}/git/conflict", get(conflict::conflict))
        .route("/worktrees/{id}/git/commit", get(git::commit_detail))
        .route(TEMPLATES_PATH, get(git::templates))
        .route("/worktrees/{id}/typst", get(typst::preview))
        .route("/worktrees/{id}/typst/templates", get(typst::templates))
        .route("/worktrees/{id}/typst/plan", get(typst::plan_document))
        .route("/worktrees/{id}/graph/revisions", get(graphs::revisions))
        .route(
            "/worktrees/{id}/graph/outline",
            post(graphs::read::<graphs::OutlineAsk>),
        )
        .route("/worktrees/{id}/graph/rows", post(graphs::read::<Rows>))
        .route("/worktrees/{id}/graph/search", post(graphs::read::<Search>))
        .route("/worktrees/{id}/graph/focus", post(graphs::read::<Focus>))
        .route("/worktrees/{id}/graph/routes", post(graphs::read::<Paths>))
        .route(
            "/worktrees/{id}/graph/records",
            post(graphs::read::<graphs::RecordsAsk>),
        )
        .route(
            "/worktrees/{id}/graph/facts",
            post(graphs::read::<graphs::FactsAsk>),
        )
        .route(
            "/worktrees/{id}/graph/evidence",
            post(graphs::read::<graphs::EvidenceAsk>),
        )
        .route(
            "/worktrees/{id}/graph/batches",
            post(graphs::read::<graphs::BatchesAsk>),
        )
        .route(
            "/worktrees/{id}/graph/attachment",
            post(graphs::read::<graphs::AttachAsk>),
        )
        .route("/worktrees/{id}/graph/diff", post(graphs::diff))
        .route("/worktrees/{id}/graph/queue", post(graphs::read::<Queue>))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

pub(crate) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .merge(page::routes())
        .route("/worktrees/{id}/git/commit", post(git::commit))
        .route("/worktrees/{id}/read", get(files::read))
        .route(
            "/worktrees/{id}/preview",
            get(preview::preview).head(preview::probe),
        )
        .route("/worktrees/{id}/hash", get(preview::hash))
        .route(
            "/worktrees/{id}/sheet",
            get(sheets::sheet)
                .merge(put(sheets::save).layer(DefaultBodyLimit::max(MAX_ENGINE_BYTES as usize))),
        )
        .route(SHEET_CONVERT_PATH, post(sheets::convert_bytes))
        .route(PDF_DIFF_PATH, post(pdfs::diff))
        .route(
            "/worktrees/{id}/write",
            post(files::write).layer(DefaultBodyLimit::max(TEXT_BODY_LIMIT)),
        )
        .route(
            "/worktrees/{id}/write-bytes",
            put(files::write_bytes).layer(DefaultBodyLimit::max(BYTES_BODY_LIMIT)),
        )
        .route(
            "/worktrees/{id}/create",
            post(files::create).layer(DefaultBodyLimit::max(TEXT_BODY_LIMIT)),
        )
        .route("/worktrees/{id}/typst/new", post(typst::new_document))
        .route(DRAWING_EXPORT_PATH, post(drawing::export))
        .route("/worktrees/{id}/graph/review", post(graphs::review))
        .route("/worktrees/{id}/rename", post(files::rename))
        .route("/worktrees/{id}/copy", post(files::copy))
        .route("/worktrees/{id}/delete", post(files::delete))
        .route("/worktrees/{id}/upload", put(upload::upload))
        .route("/worktrees/{id}/upload/check", post(upload::check))
        .route("/worktrees/{id}/replace/apply", post(replace::apply))
        .route("/worktrees/{id}/git/blob", get(git::blob))
        .route("/worktrees/{id}/git/resolve", post(conflict::resolve))
        .route("/worktrees/{id}/git/stage", post(git::stage))
        .route("/worktrees/{id}/git/unstage", post(git::unstage))
        .route("/worktrees/{id}/git/discard", post(git::discard))
        .route("/worktrees/{id}/git/hunk", post(git::hunk))
        .route("/worktrees/{id}/git/undo-commit", post(git::undo_commit))
        .route("/worktrees/{id}/git/fetch", post(git::fetch))
        .route("/worktrees/{id}/git/push", post(git::push))
        .route(PUBLISH_PATH, post(git::publish))
        .route("/worktrees/{id}/git/pull", post(git::pull))
        .route("/worktrees/{id}/git/switch", post(git::switch))
        .route("/worktrees/{id}/git/branch", post(git::branch))
        .route(
            "/worktrees/{id}/git/branch/delete",
            post(git::delete_branch),
        )
        .route(
            "/worktrees/{id}/git/remote-branch/delete",
            post(git::delete_remote_branch),
        )
        .route("/worktrees/{id}/git/tag/delete", post(git::delete_tag))
        .route(
            "/worktrees/{id}/git/checkout-detached",
            post(git::checkout_detached),
        )
        .route("/worktrees/{id}/git/tag", post(git::tag))
        .route("/worktrees/{id}/git/cherry-pick", post(git::cherry_pick))
        .route("/worktrees/{id}/git/merge", post(git::merge))
        .route("/worktrees/{id}/git/abort", post(git::abort))
        .route("/worktrees/{id}/git/stash", post(git::stash))
        .route("/worktrees/{id}/git/stash/apply", post(git::stash_apply))
        .route("/worktrees/{id}/git/stash/pop", post(git::stash_pop))
        .route("/worktrees/{id}/git/stash/drop", post(git::stash_drop))
        .route(STREAM_TICKET_PATH, post(streams::ticket))
        .route(PLAY_TICKET_PATH, post(files::play_ticket))
        .route(SVG_FRAME_TICKET_PATH, post(files::svg_frame_ticket))
        .route(DOWNLOAD_TICKET_PATH, post(download::ticket))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// The sockets a ticket opens instead of a bearer token.
pub(crate) fn socket_routes() -> Router<Arc<NodeState>> {
    Router::new().route(
        "/worktrees/{id}/{stream}/connect",
        websocket::route(streams::connect),
    )
}

/// What a media element, a sandboxed frame or a download link opens with a
/// ticket.
pub(crate) fn frame_routes() -> Router<Arc<NodeState>> {
    Router::new()
        .merge(page::frame_routes())
        .route(PLAY_PATH, get(files::play))
        .route(SVG_FRAME_PATH, get(files::svg_frame))
        .route(DOWNLOAD_PATH, get(download::download))
}

/// Where `route` of the node whose frames sit under `prefix` serves the file at `path`, which
/// a ticket for that file is minted for.
pub(crate) fn file_scope(prefix: &str, route: &str, id: &str, path: &str) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair(PATH_FIELD, path);
    format!(
        "{prefix}{}?{}",
        route.replace(ID_SEGMENT, id),
        query.finish()
    )
}
