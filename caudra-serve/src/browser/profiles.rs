//! The named browser profiles' routes: list, make and remove them, set their filter lists and
//! extensions, and pick the one a project uses.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use caudra_browser::wire::{
    AssignProfile, BrowserStatus, CreateProfile, ProfileView, SetExtensions, SetFilterLists,
};
use http::StatusCode;

use super::service::ProfileError;
use super::{ApiError, known};
use crate::link::spawn_blocking;
use crate::node::NodeState;

pub(crate) const PROFILES_PATH: &str = "/browser/profiles";
pub(crate) const PROFILE_PATH: &str = "/browser/profiles/{name}";
pub(crate) const PROFILE_FILTERS_PATH: &str = "/browser/profiles/{name}/filters";
pub(crate) const PROFILE_EXTENSIONS_PATH: &str = "/browser/profiles/{name}/extensions";
pub(crate) const PROJECT_PROFILE_PATH: &str = "/browser/{project}/profile";

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(PROFILES_PATH, get(list).post(create))
        .route(PROFILE_PATH, delete(remove))
        .route(PROFILE_FILTERS_PATH, put(set_filter_lists))
        .route(PROFILE_EXTENSIONS_PATH, put(set_extensions))
        .route(PROJECT_PROFILE_PATH, put(assign))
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
            ProfileError::Store(_) | ProfileError::Files(_) => StatusCode::INTERNAL_SERVER_ERROR,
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
    let created = blocking(move || browsers.create_profile(&request.name)).await?;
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
    Ok(Json(
        state
            .projects
            .browsers()
            .set_extensions(&name, request.extensions)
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
