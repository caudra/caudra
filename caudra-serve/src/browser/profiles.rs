//! The named browser profiles' routes: list, make and remove them, set their filter lists and
//! extensions, import cookies into them or into a project's profile, and pick the one a project
//! uses.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use caudra_browser::cookies::CookieError;
use caudra_browser::wire::{
    AssignProfile, BrowserStatus, CookieImport, CookieReport, CreateProfile, ProfileView,
    SetExtensions, SetFilterLists,
};
use caudra_config::browser::FilterList;
use caudra_storage::spaces::GENERAL;
use http::StatusCode;

use super::service::{CookieTarget, ProfileError};
use super::{ApiError, known};
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::spaces::{UNKNOWN_SPACE_KIND, unknown_space};

pub(crate) const PROFILES_PATH: &str = "/browser/profiles";
pub(crate) const PROFILE_PATH: &str = "/browser/profiles/{name}";
pub(crate) const PROFILE_FILTERS_PATH: &str = "/browser/profiles/{name}/filters";
pub(crate) const PROFILE_EXTENSIONS_PATH: &str = "/browser/profiles/{name}/extensions";
pub(crate) const PROFILE_COOKIES_PATH: &str = "/browser/profiles/{name}/cookies";
pub(crate) const PROFILE_COOKIES_PREVIEW_PATH: &str = "/browser/profiles/{name}/cookies/preview";
pub(crate) const PROJECT_PROFILE_PATH: &str = "/browser/{project}/profile";
pub(crate) const PROJECT_COOKIES_PATH: &str = "/browser/{project}/cookies";
pub(crate) const PROJECT_COOKIES_PREVIEW_PATH: &str = "/browser/{project}/cookies/preview";
pub(crate) const COOKIES_OUTSIDE_ROOTS: &str = "Cookie import reads any file on this machine, so it does not run for a hub held to the roots of the link limits";
pub(crate) const EXTENSIONS_OUTSIDE_ROOTS: &str = "An extension can be any directory on this machine, so a hub held to the roots of the link limits loads none";
pub(crate) const FILTER_FILES_OUTSIDE_ROOTS: &str = "A filter list file can be any file on this machine, so a hub held to the roots of the link limits takes only presets and URLs";

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(PROFILES_PATH, get(list).post(create))
        .route(PROFILE_PATH, delete(remove))
        .route(PROFILE_FILTERS_PATH, put(set_filter_lists))
        .route(PROFILE_EXTENSIONS_PATH, put(set_extensions))
        .route(PROFILE_COOKIES_PREVIEW_PATH, post(preview_profile_cookies))
        .route(PROFILE_COOKIES_PATH, post(import_profile_cookies))
        .route(PROJECT_PROFILE_PATH, put(assign))
        .route(PROJECT_COOKIES_PREVIEW_PATH, post(preview_project_cookies))
        .route(PROJECT_COOKIES_PATH, post(import_project_cookies))
}

impl From<ProfileError> for ApiError {
    fn from(error: ProfileError) -> Self {
        let status = match &error {
            ProfileError::Name(_) => StatusCode::BAD_REQUEST,
            ProfileError::Exists
            | ProfileError::Open
            | ProfileError::Assigned
            | ProfileError::OwnFilterLists
            | ProfileError::OwnExtensions
            | ProfileError::ExtensionsUnsupported(_)
            | ProfileError::Busy(_) => StatusCode::CONFLICT,
            ProfileError::Missing => StatusCode::NOT_FOUND,
            ProfileError::Extension(_) => StatusCode::UNPROCESSABLE_ENTITY,
            ProfileError::Cookies(CookieError::NoDomains | CookieError::Domain(_)) => {
                StatusCode::BAD_REQUEST
            }
            ProfileError::Cookies(_) => StatusCode::UNPROCESSABLE_ENTITY,
            ProfileError::Browser(_) => StatusCode::SERVICE_UNAVAILABLE,
            ProfileError::Space(error) if let Some(refusal) = unknown_space(error) => {
                return Self {
                    reason: Some(UNKNOWN_SPACE_KIND),
                    ..Self::new(StatusCode::NOT_FOUND, refusal)
                };
            }
            ProfileError::Store(_) | ProfileError::Space(_) | ProfileError::Files(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        Self::new(status, error)
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ProfileError> + Send + 'static,
) -> Result<T, ApiError> {
    spawn_blocking(work)
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .map_err(ApiError::from)
}

async fn list(State(state): State<Arc<NodeState>>) -> Result<Json<Vec<ProfileView>>, ApiError> {
    let browsers = state.projects.browsers();
    blocking(move || browsers.profiles()).await.map(Json)
}

async fn create(
    State(state): State<Arc<NodeState>>,
    Json(request): Json<CreateProfile>,
) -> Result<(StatusCode, Json<ProfileView>), ApiError> {
    let browsers = state.projects.browsers();
    let space = request.space.unwrap_or(GENERAL);
    let created = blocking(move || browsers.create_profile(&request.name, space)).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn remove(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.projects.browsers().delete_profile(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Makes named profile `name` filter with the lists the body names.
async fn set_filter_lists(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    Json(request): Json<SetFilterLists>,
) -> Result<Json<ProfileView>, ApiError> {
    if request
        .filter_lists
        .iter()
        .any(|list| matches!(list, FilterList::File(_)))
    {
        reads_any_file(&state, FILTER_FILES_OUTSIDE_ROOTS)?;
    }
    let browsers = state.projects.browsers();
    blocking(move || browsers.set_filter_lists(&name, request.filter_lists))
        .await
        .map(Json)
}

/// Makes named profile `name` load the unpacked extensions the body names, starting its running
/// browser again.
async fn set_extensions(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    Json(request): Json<SetExtensions>,
) -> Result<Json<ProfileView>, ApiError> {
    if !request.extensions.is_empty() {
        reads_any_file(&state, EXTENSIONS_OUTSIDE_ROOTS)?;
    }
    Ok(Json(
        state
            .projects
            .browsers()
            .set_extensions(&name, request.extensions)
            .await?,
    ))
}

/// Refuses, for `reason`, what may read any file here on a hub held to the
/// roots of the link limits.
fn reads_any_file(state: &NodeState, reason: &'static str) -> Result<(), ApiError> {
    match state.projects.roots() {
        Some(_) => Err(ApiError::new(StatusCode::FORBIDDEN, reason)),
        None => Ok(()),
    }
}

/// What importing the cookies the body names into named profile `name` would bring in.
async fn preview_profile_cookies(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    Json(request): Json<CookieImport>,
) -> Result<Json<CookieReport>, ApiError> {
    reads_any_file(&state, COOKIES_OUTSIDE_ROOTS)?;
    let target = CookieTarget::Profile(&name);
    Ok(Json(
        state
            .projects
            .browsers()
            .preview_cookies(target, request)
            .await?,
    ))
}

/// Imports the cookies the body names into named profile `name`.
async fn import_profile_cookies(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    Json(request): Json<CookieImport>,
) -> Result<Json<CookieReport>, ApiError> {
    reads_any_file(&state, COOKIES_OUTSIDE_ROOTS)?;
    let target = CookieTarget::Profile(&name);
    Ok(Json(
        state
            .projects
            .browsers()
            .import_cookies(target, request)
            .await?,
    ))
}

/// What importing the cookies the body names into the profile project `project` uses would
/// bring in.
async fn preview_project_cookies(
    State(state): State<Arc<NodeState>>,
    Path(project): Path<String>,
    Json(request): Json<CookieImport>,
) -> Result<Json<CookieReport>, ApiError> {
    reads_any_file(&state, COOKIES_OUTSIDE_ROOTS)?;
    known(&state, &project).await?;
    let target = CookieTarget::Project(&project);
    Ok(Json(
        state
            .projects
            .browsers()
            .preview_cookies(target, request)
            .await?,
    ))
}

/// Imports the cookies the body names into the profile project `project` uses.
async fn import_project_cookies(
    State(state): State<Arc<NodeState>>,
    Path(project): Path<String>,
    Json(request): Json<CookieImport>,
) -> Result<Json<CookieReport>, ApiError> {
    reads_any_file(&state, COOKIES_OUTSIDE_ROOTS)?;
    known(&state, &project).await?;
    let target = CookieTarget::Project(&project);
    Ok(Json(
        state
            .projects
            .browsers()
            .import_cookies(target, request)
            .await?,
    ))
}

/// Makes project `project` use the profile the body names, or its own.
async fn assign(
    State(state): State<Arc<NodeState>>,
    Path(project): Path<String>,
    Json(request): Json<AssignProfile>,
) -> Result<Json<BrowserStatus>, ApiError> {
    known(&state, &project).await?;
    let browsers = state.projects.browsers();
    browsers
        .assign(&project, request.profile.as_deref())
        .await?;
    Ok(Json(browsers.status(&project).await?))
}
