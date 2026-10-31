mod files;
mod git;
mod replace;
mod streams;
#[cfg(test)]
mod tests;

use std::io::ErrorKind;
use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use caudra_files::fs::confined::{self, MAX_FILE_BYTES, Root};
use caudra_files::fs::read::SaveError;
use caudra_files::scm::repo::ScmError;
use http::StatusCode;
use serde::Serialize;
use tokio::task;
use url::form_urlencoded;

use crate::projects::{Change, ProjectError, Projects};
use crate::removals::{Access, Using};
use crate::routes::AppState;

pub(crate) const PLAY_PATH: &str = "/api/worktrees/{id}/play";
pub(crate) const SVG_FRAME_PATH: &str = "/api/worktrees/{id}/svg-frame";
const PLAY_TICKET_PATH: &str = "/api/worktrees/{id}/play-ticket";
const SVG_FRAME_TICKET_PATH: &str = "/api/worktrees/{id}/svg-frame-ticket";
const ID_SEGMENT: &str = "{id}";
const PATH_FIELD: &str = "path";
const INCLUDE_IGNORED_FIELD: &str = "include_ignored";
const INCLUDED: &str = "true";
const BUSY: &str = "This worktree is busy or being removed; retry after the operation finishes";
const STOPPING: &str = "The server is stopping";
const BODY_LIMIT: usize = MAX_FILE_BYTES as usize * 2;

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

#[derive(Serialize)]
struct ErrorReply {
    error: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl ToString) -> Self {
        Self {
            status,
            message: message.to_string(),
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
            confined::Error::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            confined::Error::Save(SaveError::Stale(_)) => StatusCode::PRECONDITION_FAILED,
            confined::Error::Io(error) => match error.kind() {
                ErrorKind::NotFound => StatusCode::NOT_FOUND,
                ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty => StatusCode::CONFLICT,
                ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
                ErrorKind::NotADirectory | ErrorKind::IsADirectory | ErrorKind::InvalidInput => {
                    StatusCode::BAD_REQUEST
                }
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, error)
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
        let status = if matches!(error, ScmError::TooLarge) {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        Self::new(status, error)
    }
}

struct Admission {
    root: Root,
    _claim: Using,
    _change: Change,
}

async fn admit(state: Arc<AppState>, id: String, access: Access) -> Result<Admission, ApiError> {
    let change = state
        .projects
        .changing()
        .start()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, STOPPING))?;
    let removals = state.projects.removals();
    let (_, worktree) = task::spawn_blocking(move || state.projects.worktree(&id))
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))??;
    let claim = removals
        .use_worktree(&worktree.root, access)
        .await
        .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, BUSY))?;
    task::spawn_blocking(move || {
        Ok(Admission {
            root: Root::new(&worktree.root)?,
            _claim: claim,
            _change: change,
        })
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
}

async fn run<T: Send + 'static>(
    state: Arc<AppState>,
    id: String,
    access: Access,
    work: impl FnOnce(&Root, &Projects) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let admission = admit(Arc::clone(&state), id, access).await?;
    task::spawn_blocking(move || {
        let result = work(&admission.root, &state.projects);
        drop(admission);
        result
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/worktrees/{id}/tree", get(files::tree))
        .route("/api/worktrees/{id}/read", get(files::read))
        .route("/api/worktrees/{id}/write", post(files::write))
        .route("/api/worktrees/{id}/create", post(files::create))
        .route("/api/worktrees/{id}/rename", post(files::rename))
        .route("/api/worktrees/{id}/delete", post(files::delete))
        .route("/api/worktrees/{id}/quick-open", get(files::quick_open))
        .route(
            "/api/worktrees/{id}/replace/preview",
            post(replace::preview),
        )
        .route("/api/worktrees/{id}/replace/apply", post(replace::apply))
        .route("/api/worktrees/{id}/git/status", get(git::status))
        .route("/api/worktrees/{id}/git/log", get(git::log))
        .route("/api/worktrees/{id}/git/diff", get(git::diff))
        .route("/api/worktrees/{id}/git/stage", post(git::stage))
        .route("/api/worktrees/{id}/git/unstage", post(git::unstage))
        .route("/api/worktrees/{id}/git/discard", post(git::discard))
        .route("/api/worktrees/{id}/git/commit", post(git::commit))
        .route("/api/worktrees/{id}/git/push", post(git::push))
        .route("/api/worktrees/{id}/git/pull", post(git::pull))
        .route("/api/worktrees/{id}/git/branches", get(git::branches))
        .route("/api/worktrees/{id}/{stream}/ticket", post(streams::ticket))
        .route(PLAY_TICKET_PATH, post(files::play_ticket))
        .route(SVG_FRAME_TICKET_PATH, post(files::svg_frame_ticket))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// The routes a ticket opens instead of a bearer token.
pub(crate) fn ticketed_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/worktrees/{id}/{stream}/connect",
            get(streams::connect),
        )
        .route(PLAY_PATH, get(files::play))
        .route(SVG_FRAME_PATH, get(files::svg_frame))
}

/// Where `route` serves the file at `path`, which a ticket for that file is
/// minted for.
pub(crate) fn file_scope(route: &str, id: &str, path: &str, include_ignored: bool) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair(PATH_FIELD, path);
    if include_ignored {
        query.append_pair(INCLUDE_IGNORED_FIELD, INCLUDED);
    }
    format!("{}?{}", route.replace(ID_SEGMENT, id), query.finish())
}
