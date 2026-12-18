//! A node's computers over its API: list, create, start, stop and remove them, read their
//! logs, the image catalog, the guest kernel and its consent download, and terminals inside
//! them, which the terminal routes then serve as any other. Each refusal answers
//! `{error, reason}`. Each change and each terminal start runs in a task of its own, which a
//! dropped request does not cancel.

mod agent;
mod codrive;
mod desktop;
mod observe;
#[cfg(test)]
mod parity;
mod service;
mod streams;
mod unavailable;
mod viewer;

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use base64::DecodeError;
use caudra_agent::tools::native::computer::wire::{
    MAX_CLIPBOARD_BYTES, MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES, MIN_EXEC_TIMEOUT_SECS,
};
use caudra_computer::backend::BackendError;
use caudra_computer::catalog::{Catalog, CatalogError, CatalogImage};
use caudra_computer::desktop::DesktopError;
use caudra_computer::desktop::a11y::A11yError;
use caudra_computer::desktop::control::HoldError;
use caudra_computer::desktop::shots::ShotError;
use caudra_computer::microsandbox::OpenError;
use caudra_computer::registry::{
    Computer, CreateRequest, DesktopState, RegistryError, USER_CREATOR,
};
use caudra_computer::runtime::home::HomeError;
use caudra_computer::runtime::kernel::KernelError;
use caudra_config::computers::ComputerNetwork;
use caudra_link::Acting;
use caudra_link::control::ProcessKind;
use caudra_storage::computers::ComputerStoreError;
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::JoinError;
use workcell_output_filter::{render_terminal, strip_escape_sequences};

use crate::auth::Principal;
use crate::instance::{ServiceHost, service_host};
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::terminal::{Inside, TerminalInfo, TerminalRefusal};

pub(crate) use agent::{CALL_TIMEOUT, command_line_routes, reply};
#[cfg(test)]
pub(crate) use codrive::DESKTOP_ANOTHER_RUN;
#[cfg(debug_assertions)]
pub use desktop::desktop_clipboard;
#[cfg(debug_assertions)]
pub use observe::desktop_element_call;
pub(crate) use service::ComputerService;
use service::RuntimeStatus;
pub(crate) use unavailable::{COMPUTERS_PATH, DESKTOP_TICKET_PATH};
use unavailable::{ErrorReply, REASON_UNAVAILABLE, UNAVAILABLE_MESSAGE};
#[cfg(test)]
pub(crate) use viewer::{DESKTOP_CONNECT_PATH, DESKTOP_PROTOCOL};

pub(crate) const COMPUTER_PATH: &str = "/computers/{name}";
const START_PATH: &str = "/computers/{name}/start";
pub(crate) const STOP_PATH: &str = "/computers/{name}/stop";
const LOGS_PATH: &str = "/computers/{name}/logs";
pub(crate) const TERMINALS_PATH: &str = "/computers/{name}/terminals";
#[cfg(test)]
pub(crate) const NAME_PLACEHOLDER: &str = "{name}";
/// This and [`RUNTIME_PATH`] sit where a computer's name would, which
/// [`caudra_computer::name::RESERVED_NAMES`] keeps from naming one.
const IMAGES_PATH: &str = "/computers/images";
const RUNTIME_PATH: &str = "/computers/runtime";
const INSTALL_PATH: &str = "/computers/runtime/install";
/// Room for a create's name, image reference and project.
const BODY_LIMIT: usize = 16 * 1024;
const MISSING_STATE: &str = "missing";
const DEFAULT_LOG_BYTES: usize = 64 * 1024;
const MAX_LOG_BYTES: usize = 1024 * 1024;
/// Where a terminal starts in a computer whose image names no user.
const GUEST_ROOT: &str = "/";

const REASON_RUNTIME_MISSING: &str = "runtime_missing";
const REASON_CONSENT_REQUIRED: &str = "consent_required";
const REASON_DEVICE_ONLY: &str = "device_only";
const REASON_INSTALLING: &str = "installing";
const REASON_UNSUPPORTED: &str = "unsupported";
const REASON_INVALID: &str = "invalid";
const REASON_INVALID_NAME: &str = "invalid_name";
const REASON_NOT_FOUND: &str = "not_found";
const REASON_NAME_TAKEN: &str = "name_taken";
const REASON_RUNNING: &str = "running";
const REASON_NOT_RUNNING: &str = "not_running";
const REASON_MISSING: &str = "missing";
const REASON_TOO_MANY_RUNNING: &str = "too_many_running";
const REASON_IMAGE_NOT_FOUND: &str = "image_not_found";
const REASON_TIMED_OUT: &str = "timed_out";
const REASON_OUTSIDE_ROOTS: &str = "outside_roots";
const REASON_TOO_MANY_TERMINALS: &str = "too_many_terminals";
const REASON_STOPPING: &str = "stopping";
const REASON_FAILED: &str = "failed";
const REASON_NO_DESKTOP: &str = "no_desktop";
const REASON_DESKTOP_UNREACHABLE: &str = "desktop_unreachable";
const REASON_USER_CONTROLS: &str = "user_controls";
const REASON_SERVED_ELSEWHERE: &str = "served_elsewhere";

#[derive(Debug, Error)]
pub(crate) enum ComputerRefusal {
    #[error("{UNAVAILABLE_MESSAGE}")]
    Unavailable,
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error("download the computers' Linux kernel first")]
    RuntimeMissing,
    #[error(transparent)]
    Open(OpenError),
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Store(#[from] ComputerStoreError),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error("downloading the kernel needs the user's consent")]
    ConsentRequired,
    #[error("only a signed-in browser may download the kernel, with the user's consent")]
    DeviceOnly,
    #[error("the kernel is already downloading")]
    Installing,
    #[error("{message}")]
    Request { status: StatusCode, message: String },
    #[error(transparent)]
    Terminal(#[from] TerminalRefusal),
    #[error("a computer task stopped: {0}")]
    Task(#[from] JoinError),
    #[error("{path} is {bytes} bytes, more than the {MAX_FILE_BYTES} a file may be")]
    TooLarge { path: String, bytes: usize },
    #[error("{0} is not UTF-8 text; use download for it")]
    NotText(String),
    #[error("the data to upload is not base64: {0}")]
    NotBase64(#[from] DecodeError),
    #[error("terminal {terminal} runs in computer {computer}")]
    OtherComputer { terminal: u64, computer: String },
    #[error(
        "timeout_sec must be from {MIN_EXEC_TIMEOUT_SECS} to {MAX_EXEC_TIMEOUT_SECS} seconds, not {0}"
    )]
    Timeout(u64),
    #[error(transparent)]
    Desktop(#[from] DesktopError),
    #[error("the clipboard text is {0} bytes, more than the {MAX_CLIPBOARD_BYTES} it may be")]
    ClipboardTooLarge(usize),
    #[error("the clipboard call failed: {0}")]
    Clipboard(String),
    #[error("this machine's computers run in its `caudra serve`, which a hub reaches as well")]
    ServedElsewhere,
}

impl From<JsonRejection> for ComputerRefusal {
    fn from(rejection: JsonRejection) -> Self {
        Self::Request {
            status: rejection.status(),
            message: rejection.body_text(),
        }
    }
}

impl From<ShotError> for ComputerRefusal {
    fn from(error: ShotError) -> Self {
        Self::Desktop(error.into())
    }
}

impl From<A11yError> for ComputerRefusal {
    fn from(error: A11yError) -> Self {
        Self::Desktop(error.into())
    }
}

impl From<QueryRejection> for ComputerRefusal {
    fn from(rejection: QueryRejection) -> Self {
        Self::Request {
            status: rejection.status(),
            message: rejection.body_text(),
        }
    }
}

impl ComputerRefusal {
    fn status_and_reason(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Unavailable => (StatusCode::NOT_FOUND, REASON_UNAVAILABLE),
            Self::RuntimeMissing => (StatusCode::CONFLICT, REASON_RUNTIME_MISSING),
            Self::ConsentRequired => (StatusCode::BAD_REQUEST, REASON_CONSENT_REQUIRED),
            Self::DeviceOnly => (StatusCode::FORBIDDEN, REASON_DEVICE_ONLY),
            Self::Installing => (StatusCode::CONFLICT, REASON_INSTALLING),
            Self::ServedElsewhere => (StatusCode::CONFLICT, REASON_SERVED_ELSEWHERE),
            Self::Kernel(KernelError::UnsupportedArch(_)) => {
                (StatusCode::UNPROCESSABLE_ENTITY, REASON_UNSUPPORTED)
            }
            Self::Request { status, .. } => (*status, REASON_INVALID),
            Self::Registry(error) => registry_status(error),
            Self::Store(ComputerStoreError::Unknown(_)) => {
                (StatusCode::NOT_FOUND, REASON_NOT_FOUND)
            }
            Self::Terminal(refusal) => (refusal.status(), terminal_reason(refusal)),
            Self::TooLarge { .. } => (StatusCode::PAYLOAD_TOO_LARGE, REASON_INVALID),
            Self::NotText(_)
            | Self::NotBase64(_)
            | Self::Timeout(_)
            | Self::ClipboardTooLarge(_)
            | Self::Desktop(
                DesktopError::Shot(_)
                | DesktopError::Key(_)
                | DesktopError::ScreenChanged
                | DesktopError::ShotOutdated
                | DesktopError::Hold(HoldError::NeedsSession | HoldError::Unknown(_))
                | DesktopError::A11y(
                    A11yError::Unknown(_)
                    | A11yError::Expired(_)
                    | A11yError::Superseded(_)
                    | A11yError::NoElement { .. }
                    | A11yError::NoHelper,
                ),
            ) => (StatusCode::BAD_REQUEST, REASON_INVALID),
            Self::Desktop(DesktopError::Hold(HoldError::OtherSession)) => {
                (StatusCode::CONFLICT, REASON_USER_CONTROLS)
            }
            Self::Desktop(DesktopError::Unreachable(_) | DesktopError::Stalled(_)) => {
                (StatusCode::SERVICE_UNAVAILABLE, REASON_DESKTOP_UNREACHABLE)
            }
            Self::Desktop(DesktopError::TookControl | DesktopError::UserHolds) => {
                (StatusCode::CONFLICT, REASON_USER_CONTROLS)
            }
            Self::Desktop(DesktopError::Expired(_)) => {
                (StatusCode::GATEWAY_TIMEOUT, REASON_TIMED_OUT)
            }
            Self::Desktop(_) | Self::Clipboard(_) => (StatusCode::BAD_GATEWAY, REASON_FAILED),
            Self::OtherComputer { .. } => (StatusCode::CONFLICT, REASON_INVALID),
            Self::Open(_)
            | Self::Home(_)
            | Self::Kernel(_)
            | Self::Store(_)
            | Self::Catalog(_)
            | Self::Task(_) => (StatusCode::INTERNAL_SERVER_ERROR, REASON_FAILED),
        }
    }
}

fn registry_status(error: &RegistryError) -> (StatusCode, &'static str) {
    match error {
        RegistryError::Name(_) => (StatusCode::BAD_REQUEST, REASON_INVALID_NAME),
        RegistryError::Invalid(_)
        | RegistryError::Backend(BackendError::Invalid(_) | BackendError::NotAFile(_)) => {
            (StatusCode::BAD_REQUEST, REASON_INVALID)
        }
        RegistryError::Backend(BackendError::TooLarge { .. }) => {
            (StatusCode::PAYLOAD_TOO_LARGE, REASON_INVALID)
        }
        RegistryError::Store(ComputerStoreError::Unknown(_))
        | RegistryError::Backend(BackendError::NotFound(_)) => {
            (StatusCode::NOT_FOUND, REASON_NOT_FOUND)
        }
        RegistryError::Store(ComputerStoreError::NameTaken(_))
        | RegistryError::Backend(BackendError::AlreadyExists(_)) => {
            (StatusCode::CONFLICT, REASON_NAME_TAKEN)
        }
        RegistryError::Running(_) | RegistryError::Backend(BackendError::StillRunning(_)) => {
            (StatusCode::CONFLICT, REASON_RUNNING)
        }
        RegistryError::Backend(BackendError::AddressInUse) => (StatusCode::CONFLICT, REASON_FAILED),
        RegistryError::Backend(BackendError::NotRunning(_)) => {
            (StatusCode::CONFLICT, REASON_NOT_RUNNING)
        }
        RegistryError::Missing(_) => (StatusCode::CONFLICT, REASON_MISSING),
        RegistryError::Replaced(_) => (StatusCode::CONFLICT, REASON_INVALID),
        RegistryError::NoDesktop(_) | RegistryError::DesktopUnpublished(_) => {
            (StatusCode::CONFLICT, REASON_NO_DESKTOP)
        }
        RegistryError::TooManyRunning { .. } => (StatusCode::CONFLICT, REASON_TOO_MANY_RUNNING),
        RegistryError::Backend(BackendError::ImageNotFound(_)) => {
            (StatusCode::NOT_FOUND, REASON_IMAGE_NOT_FOUND)
        }
        RegistryError::Backend(BackendError::TimedOut(_)) => {
            (StatusCode::GATEWAY_TIMEOUT, REASON_TIMED_OUT)
        }
        RegistryError::Store(ComputerStoreError::Session(_))
        | RegistryError::Backend(BackendError::SpawnFailed(_) | BackendError::Runtime(_))
        | RegistryError::Catalog(_)
        | RegistryError::Settings { .. }
        | RegistryError::Secret(_)
        | RegistryError::DesktopPort(_)
        | RegistryError::CapacityLock { .. }
        | RegistryError::Task(_) => (StatusCode::INTERNAL_SERVER_ERROR, REASON_FAILED),
    }
}

fn terminal_reason(refusal: &TerminalRefusal) -> &'static str {
    match refusal {
        TerminalRefusal::OutsideRoots(_) => REASON_OUTSIDE_ROOTS,
        TerminalRefusal::TooMany | TerminalRefusal::LeftRunning => REASON_TOO_MANY_TERMINALS,
        TerminalRefusal::Stopping => REASON_STOPPING,
        refusal if refusal.status().is_client_error() => REASON_INVALID,
        _ => REASON_FAILED,
    }
}

impl IntoResponse for ComputerRefusal {
    fn into_response(self) -> Response {
        let (status, reason) = self.status_and_reason();
        if status.is_server_error() {
            tracing::error!(error = %self, reason, "computer route failed");
        } else {
            tracing::debug!(error = %self, reason, "computer route refused");
        }
        let reply = ErrorReply {
            error: self.to_string(),
            reason,
        };
        (status, Json(reply)).into_response()
    }
}

/// A computer as the API lists it.
#[derive(Serialize)]
struct ComputerView<'a> {
    name: &'a str,
    id: &'a ComputerId,
    image: &'a str,
    image_id: Option<&'a str>,
    image_digest: Option<&'a str>,
    /// `missing` when the backend lost the computer's VM.
    state: &'static str,
    cpus: u32,
    memory_mib: u32,
    disk_gib: u32,
    network: ComputerNetwork,
    project: Option<&'a str>,
    created_by: &'a str,
    created_ms: u64,
    used_ms: u64,
    capabilities: CapabilitiesView<'a>,
    /// How the desktop of a running desktop computer stands, when this server booted it.
    #[serde(skip_serializing_if = "Option::is_none")]
    desktop: Option<DesktopView<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum DesktopView<'a> {
    Starting,
    Ready,
    Failed { reason: &'a str },
}

impl<'a> From<&'a DesktopState> for DesktopView<'a> {
    fn from(state: &'a DesktopState) -> Self {
        match state {
            DesktopState::Starting => Self::Starting,
            DesktopState::Ready => Self::Ready,
            DesktopState::Failed(reason) => Self::Failed { reason },
        }
    }
}

/// What the computer's image declares it offers.
#[derive(Serialize)]
struct CapabilitiesView<'a> {
    desktop: bool,
    a11y: bool,
    user: Option<&'a str>,
}

impl<'a> From<&'a Computer> for ComputerView<'a> {
    fn from(computer: &'a Computer) -> Self {
        let (record, settings) = (&computer.record, &computer.settings);
        Self {
            name: &record.name,
            id: &record.id,
            image: &record.image_ref,
            image_id: settings.image_id.as_deref(),
            image_digest: record.image_digest.as_deref(),
            state: computer.state.map_or(MISSING_STATE, |state| state.as_str()),
            cpus: settings.cpus,
            memory_mib: settings.memory_mib,
            disk_gib: settings.disk_gib,
            network: settings.network,
            project: record.project.as_deref(),
            created_by: &record.created_by,
            created_ms: record.created_ms,
            used_ms: record.used_ms,
            capabilities: CapabilitiesView {
                desktop: settings.capabilities.has_desktop(),
                a11y: settings.capabilities.a11y.is_some(),
                user: settings.capabilities.user.as_deref(),
            },
            desktop: computer.desktop.as_ref().map(DesktopView::from),
        }
    }
}

#[derive(Deserialize)]
struct CreateBody {
    name: String,
    /// A catalog id or an OCI reference.
    image: String,
    cpus: Option<u32>,
    memory_mib: Option<u32>,
    disk_gib: Option<u32>,
    network: Option<ComputerNetwork>,
    project: Option<String>,
}

#[derive(Deserialize)]
struct RemoveQuery {
    /// Stops a running computer first, which is otherwise refused.
    #[serde(default)]
    stop: bool,
}

#[derive(Deserialize)]
struct LogsQuery {
    bytes: Option<usize>,
}

#[derive(Serialize)]
struct Logs {
    output: String,
    /// Older output was left out.
    truncated: bool,
}

#[derive(Deserialize)]
struct InstallBody {
    #[serde(default)]
    consent: bool,
}

/// The routes a device token or the secret opens.
pub(crate) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(COMPUTERS_PATH, get(list).post(create))
        .route(IMAGES_PATH, get(images))
        .route(RUNTIME_PATH, get(runtime))
        .route(INSTALL_PATH, post(install))
        .route(COMPUTER_PATH, get(computer).delete(remove))
        .route(START_PATH, post(start))
        .route(STOP_PATH, post(stop))
        .route(LOGS_PATH, get(logs))
        .route(TERMINALS_PATH, post(open_terminal))
        .route(DESKTOP_TICKET_PATH, post(viewer::ticket))
        .route(viewer::DESKTOP_CONNECT_PATH, get(viewer::connect))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// Refuses the computers routes of a `caudra node` while the `caudra serve` of its state directory
/// runs, which runs this machine's computers then.
pub(crate) async fn unless_served_elsewhere(
    State(state): State<Arc<NodeState>>,
    request: Request,
    next: Next,
) -> Response {
    if state.kind != ProcessKind::Headless {
        return next.run(request).await;
    }
    let state_dir = state.state_dir.clone();
    let host = spawn_blocking(move || service_host(&state_dir, true))
        .await
        .unwrap_or(ServiceHost::Here);
    match host {
        ServiceHost::Serve => ComputerRefusal::ServedElsewhere.into_response(),
        ServiceHost::Here | ServiceHost::Node => next.run(request).await,
    }
}

fn service(state: &NodeState) -> Result<&Arc<ComputerService>, ComputerRefusal> {
    state.computers.as_ref().ok_or(ComputerRefusal::Unavailable)
}

/// Every computer, none while the kernel is missing.
async fn list(State(state): State<Arc<NodeState>>) -> Result<Response, ComputerRefusal> {
    let listed = service(&state)?.list().await?;
    let views: Vec<ComputerView> = listed.iter().map(ComputerView::from).collect();
    Ok(Json(views).into_response())
}

/// Creates and boots a computer for the person using the page.
async fn create(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<CreateBody>, JsonRejection>,
) -> Result<(StatusCode, Response), ComputerRefusal> {
    let Json(body) = body?;
    let request = CreateRequest {
        name: body.name,
        image: body.image,
        cpus: body.cpus,
        memory_mib: body.memory_mib,
        disk_gib: body.disk_gib,
        network: body.network,
        project: body.project,
        created_by: USER_CREATOR.to_owned(),
    };
    let created = created(service(&state)?, request).await?;
    Ok((
        StatusCode::CREATED,
        Json(ComputerView::from(&created)).into_response(),
    ))
}

async fn created(
    service: &Arc<ComputerService>,
    request: CreateRequest,
) -> Result<Computer, ComputerRefusal> {
    service
        .mutate(|computers| async move { Ok(computers.create(request).await?) })
        .await
}

async fn computer(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<Response, ComputerRefusal> {
    let computer = service(&state)?.computers().await?.get(&name).await?;
    Ok(Json(ComputerView::from(&computer)).into_response())
}

async fn start(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<Response, ComputerRefusal> {
    Ok(match started(service(&state)?, name, None).await? {
        Some(computer) => Json(ComputerView::from(&computer)).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

/// Starts computer `name`, refused when `expected` names another computer. `None` when it
/// started and its settings are unreadable, so it cannot be shown.
async fn started(
    service: &Arc<ComputerService>,
    name: String,
    expected: Option<ComputerId>,
) -> Result<Option<Computer>, ComputerRefusal> {
    service
        .mutate(move |computers| async move {
            computers.start(&name, expected.as_ref()).await?;
            match computers.get(&name).await {
                Ok(computer) => Ok(Some(computer)),
                Err(error @ RegistryError::Settings { .. }) => {
                    tracing::warn!(computer = %name, %error, "a started computer cannot be shown");
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            }
        })
        .await
}

async fn stop(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<Response, ComputerRefusal> {
    let computer = stopped(service(&state)?, name, None).await?;
    Ok(Json(ComputerView::from(&computer)).into_response())
}

async fn stopped(
    service: &Arc<ComputerService>,
    name: String,
    expected: Option<ComputerId>,
) -> Result<Computer, ComputerRefusal> {
    let computer = service
        .mutate(move |computers| async move {
            computers.stop(&name, expected.as_ref()).await?;
            Ok(computers.get(&name).await?)
        })
        .await?;
    service.desktops().close(computer.record.id);
    service.codrives().forget(computer.record.id);
    Ok(computer)
}

/// Removes computer `name` and its disk, refused when `expected` names another computer.
async fn removed(
    service: &Arc<ComputerService>,
    name: String,
    stop: bool,
    expected: Option<ComputerId>,
) -> Result<(), ComputerRefusal> {
    let computer = service
        .mutate(move |computers| async move {
            Ok(computers.remove(&name, stop, expected.as_ref()).await?)
        })
        .await?;
    service.desktops().close(computer);
    service.codrives().forget(computer);
    Ok(())
}

/// Removes a computer and its disk.
async fn remove(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    query: Result<Query<RemoveQuery>, QueryRejection>,
) -> Result<StatusCode, ComputerRefusal> {
    let Query(query) = query?;
    removed(service(&state)?, name, query.stop, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The end of the output the computer's commands wrote, at most `bytes` of it, up to
/// [`MAX_LOG_BYTES`].
async fn logs(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    query: Result<Query<LogsQuery>, QueryRejection>,
) -> Result<Json<Logs>, ComputerRefusal> {
    let Query(query) = query?;
    let max_bytes = query.bytes.unwrap_or(DEFAULT_LOG_BYTES).min(MAX_LOG_BYTES);
    let tail = service(&state)?
        .computers()
        .await?
        .logs(&name, max_bytes)
        .await?;
    Ok(Json(Logs {
        output: plain_text(&tail.bytes),
        truncated: tail.truncated,
    }))
}

/// Output as a terminal would leave it on screen, without colours, cursor moves or other
/// control characters a page would show as garbage.
fn plain_text(output: &[u8]) -> String {
    plain(&String::from_utf8_lossy(output))
}

fn plain(output: &str) -> String {
    let (rendered, _) = render_terminal(output);
    let (stripped, _) = strip_escape_sequences(&rendered);
    stripped
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect()
}

/// The images a computer may start from: the built-in catalog and `[computers] images`.
async fn images(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Vec<CatalogImage>>, ComputerRefusal> {
    let catalog = Catalog::new(&service(&state)?.config().images)?;
    Ok(Json(catalog.images().to_vec()))
}

async fn runtime(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<RuntimeStatus>, ComputerRefusal> {
    Ok(Json(service(&state)?.runtime().await?))
}

/// Starts the kernel download the user agreed to in the web UI. The secret is refused, as the
/// agent holds it whenever it runs in a terminal, and so is a hub, which no user stands behind.
async fn install(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    body: Result<Json<InstallBody>, JsonRejection>,
) -> Result<(StatusCode, Json<RuntimeStatus>), ComputerRefusal> {
    device_only(&principal)?;
    let Json(body) = body?;
    if !body.consent {
        return Err(ComputerRefusal::ConsentRequired);
    }
    let status = service(&state)?.install().await?;
    let code = if status.installed {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((code, Json(status)))
}

/// Refuses all but a person at a device, here or through a hub acting for one.
fn device_only(principal: &Principal) -> Result<(), ComputerRefusal> {
    match principal.acting() {
        Some(Acting::Device { .. }) => Ok(()),
        _ => Err(ComputerRefusal::DeviceOnly),
    }
}

/// Opens a terminal on a login shell in a running computer, as the image's user in their home
/// when the image names one. The terminal routes serve it from then on.
async fn open_terminal(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<TerminalInfo>), ComputerRefusal> {
    Ok((
        StatusCode::CREATED,
        Json(terminal_in(state, name, None, None).await?),
    ))
}

/// Opens a terminal in computer `name` for `opener`, refused when `expected` names another
/// computer. The terminal keeps the ID of the computer it opened in.
async fn terminal_in(
    state: Arc<NodeState>,
    name: String,
    expected: Option<ComputerId>,
    opener: Option<String>,
) -> Result<TerminalInfo, ComputerRefusal> {
    tokio::spawn(async move {
        let computers = service(&state)?.computers().await?;
        let computer = computers.get(&name).await?;
        let cwd = computer
            .settings
            .home()
            .unwrap_or_else(|| GUEST_ROOT.to_owned());
        let id = computer.record.id;
        let inside = Inside {
            name: name.clone(),
            id,
            opener,
        };
        state
            .terminals
            .start_in_computer(inside, cwd, |spec| async move {
                let expected = expected.unwrap_or(id);
                Ok::<_, ComputerRefusal>(computers.start_pty(&name, spec, Some(&expected)).await?)
            })
            .await
    })
    .await?
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use caudra_computer::name::RESERVED_NAMES;
    use caudra_computer::registry::{MAX_CPUS, MAX_PROJECT_BYTES};
    use futures_util::{SinkExt, StreamExt};
    use http::Method;
    use http::header::{CONTENT_TYPE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::net::TcpStream;
    use tokio::time;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::{WebSocketStream, client_async};

    use super::*;
    use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
    use crate::auth::HubCaller;
    use crate::devices::DeviceId;
    use crate::terminal::{
        OUTPUT_TAG, TERMINAL_CONNECT_PATH, TERMINAL_PATH, TERMINAL_PROTOCOL, TERMINAL_TICKET_PATH,
        TERMINALS_PATH as OWN_TERMINALS_PATH,
    };
    use crate::test_server::{RAW_MODE, Reply, TestServer, self_path, terminal_hello};

    const NAME: &str = "dev";
    const OTHER_NAME: &str = "other";
    const NOT_A_NAME: &str = "Not A Name";
    const IMAGE: &str = "docker.io/library/debian:stable";
    const MALFORMED_IMAGE: &str = "docker.io/library/debian:not a tag";
    const RUNNING: &str = "running";
    const STOPPED: &str = "stopped";
    const REASON_FIELD: &str = "reason";
    const ID_PLACEHOLDER: &str = "{id}";
    const PAGE_ID: &str = "page-1";
    const DEVICE_ID: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const HUB: &str = "hub";
    const FIRST_INPUT: u64 = 1;
    const TYPED: &str = "typed into a computer";
    const NOT_JSON: &str = "{ not json";
    const NO_IMAGE: &str = r#"{ "name": "dev" }"#;
    const JSON_TYPE: &str = "application/json";
    const COLS: u16 = 100;
    const ROWS: u16 = 30;
    /// Long enough for the echo, so a terminal that never answers fails the test.
    const WAIT: Duration = Duration::from_secs(30);

    type Socket = WebSocketStream<TcpStream>;

    struct Rig {
        server: TestServer,
    }

    impl Rig {
        fn start() -> Self {
            Self {
                server: TestServer::start(),
            }
        }

        fn as_secret(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
            let secret = self.server.server.secret().expose().to_owned();
            self.send(method, path, &secret, body)
        }

        fn send(&self, method: Method, path: &str, bearer: &str, body: Option<Value>) -> Reply {
            self.server.send(method, &self_path(path), |request| {
                let request = request.bearer_auth(bearer);
                match body {
                    Some(body) => request.json(&body),
                    None => request,
                }
            })
        }

        fn create(&self, body: Value) -> Reply {
            self.as_secret(Method::POST, COMPUTERS_PATH, Some(body))
        }

        fn created(&self, name: &str) -> Value {
            let reply = self.create(json!({ "name": name, "image": IMAGE }));
            assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
            json_of(&reply)
        }

        /// Opens a terminal in `name`, and a socket on it that said hello.
        fn open_terminal(&self, name: &str) -> (Value, Socket) {
            let opened = self.as_secret(Method::POST, &of(TERMINALS_PATH, name), None);
            assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
            let info = json_of(&opened);
            let id = &info["id"];
            let ticket = self.as_secret(Method::POST, &of_terminal(TERMINAL_TICKET_PATH, id), None);
            assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
            let ticket = json_of(&ticket)["ticket"].as_str().unwrap().to_owned();
            let addr = self.server.server.url().addr();
            let path = self_path(&of_terminal(TERMINAL_CONNECT_PATH, id));
            let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
            let protocols = format!("{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}");
            let headers = request.headers_mut();
            headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
            headers.insert(ORIGIN, self.server.origin().parse().unwrap());
            let socket = self.server.block_on(async {
                let stream = TcpStream::connect(addr).await.unwrap();
                let mut socket = client_async(request, stream).await.unwrap().0;
                let hello = terminal_hello(PAGE_ID, FIRST_INPUT, 0, RAW_MODE);
                socket.send(Message::binary(hello)).await.unwrap();
                socket
            });
            (info, socket)
        }

        /// Whether the server closes `socket` within [`WAIT`].
        fn closes(&self, socket: &mut Socket) -> bool {
            self.server.block_on(async {
                time::timeout(WAIT, async {
                    while let Some(Ok(message)) = socket.next().await {
                        if let Message::Close(_) = message {
                            return;
                        }
                    }
                })
                .await
                .is_ok()
            })
        }

        fn terminals(&self) -> Value {
            json_of(&self.as_secret(Method::GET, OWN_TERMINALS_PATH, None))
        }
    }

    fn json_of(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap()
    }

    fn of(path: &str, name: &str) -> String {
        path.replace(NAME_PLACEHOLDER, name)
    }

    fn of_terminal(path: &str, id: &Value) -> String {
        path.replace(ID_PLACEHOLDER, &id.to_string())
    }

    #[test]
    fn a_created_computer_runs_and_is_listed() {
        let rig = Rig::start();

        let created = rig.created(NAME);
        let listed = rig.as_secret(Method::GET, COMPUTERS_PATH, None);

        assert_eq!(created["name"], NAME);
        assert_eq!(created["image"], IMAGE);
        assert_eq!(created["state"], RUNNING);
        assert_eq!(created["created_by"], USER_CREATOR);
        assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
        assert_eq!(json_of(&listed), json!([created]));
    }

    #[test]
    fn a_computer_stops_and_starts_again() {
        let rig = Rig::start();
        rig.created(NAME);

        let stopped = rig.as_secret(Method::POST, &of(STOP_PATH, NAME), None);
        let got = rig.as_secret(Method::GET, &of(COMPUTER_PATH, NAME), None);
        let started = rig.as_secret(Method::POST, &of(START_PATH, NAME), None);

        assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
        assert_eq!(json_of(&stopped)["state"], STOPPED);
        assert_eq!(json_of(&got)["state"], STOPPED);
        assert_eq!(started.status, StatusCode::OK, "{}", started.body);
        assert_eq!(json_of(&started)["state"], RUNNING);
    }

    #[test]
    fn a_running_computer_is_removed_only_when_stopped_first() {
        let rig = Rig::start();
        rig.created(NAME);
        let path = of(COMPUTER_PATH, NAME);

        let refused = rig.as_secret(Method::DELETE, &path, None);
        let removed = rig.as_secret(Method::DELETE, &format!("{path}?stop=true"), None);
        let gone = rig.as_secret(Method::GET, &path, None);

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], REASON_RUNNING);
        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
        assert_eq!(json_of(&gone)[REASON_FIELD], REASON_NOT_FOUND);
    }

    #[test_case(NAME, StatusCode::CONFLICT, REASON_NAME_TAKEN; "a_name_taken")]
    #[test_case(NOT_A_NAME, StatusCode::BAD_REQUEST, REASON_INVALID_NAME; "an_invalid_name")]
    #[test_case(RESERVED_NAMES[0], StatusCode::BAD_REQUEST, REASON_INVALID_NAME; "the_images_route")]
    #[test_case(RESERVED_NAMES[1], StatusCode::BAD_REQUEST, REASON_INVALID_NAME; "the_runtime_route")]
    fn creating_is_refused_for(name: &str, status: StatusCode, reason: &str) {
        let rig = Rig::start();
        rig.created(NAME);

        let refused = rig.create(json!({ "name": name, "image": IMAGE }));

        assert_eq!(refused.status, status, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], reason);
    }

    #[test_case(json!({ "name": NAME, "image": "" }); "an_empty_image")]
    #[test_case(json!({ "name": NAME, "image": MALFORMED_IMAGE }); "a_malformed_image")]
    #[test_case(json!({ "name": NAME, "image": IMAGE, "cpus": MAX_CPUS + 1 }); "too_many_cpus")]
    #[test_case(
        json!({ "name": NAME, "image": IMAGE, "project": "/".repeat(MAX_PROJECT_BYTES + 1) });
        "a_project_too_long"
    )]
    fn a_create_out_of_bounds_is_invalid(body: Value) {
        let rig = Rig::start();

        let refused = rig.create(body);
        let listed = rig.as_secret(Method::GET, COMPUTERS_PATH, None);

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], REASON_INVALID);
        assert_eq!(json_of(&listed), json!([]));
    }

    #[test_case(NOT_JSON.to_owned(), StatusCode::BAD_REQUEST; "malformed_json")]
    #[test_case(NO_IMAGE.to_owned(), StatusCode::UNPROCESSABLE_ENTITY; "no_image")]
    #[test_case(" ".repeat(BODY_LIMIT + 1), StatusCode::PAYLOAD_TOO_LARGE; "a_body_too_large")]
    fn a_body_that_is_not_a_create_is_refused_as_json(body: String, status: StatusCode) {
        let rig = Rig::start();
        let secret = rig.server.server.secret().expose().to_owned();

        let refused = rig
            .server
            .send(Method::POST, &self_path(COMPUTERS_PATH), |request| {
                request
                    .bearer_auth(secret)
                    .header(CONTENT_TYPE, JSON_TYPE)
                    .body(body)
            });

        assert_eq!(refused.status, status, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], REASON_INVALID);
    }

    #[test]
    fn logs_answer_their_end_and_a_missing_computer_has_none() {
        let rig = Rig::start();
        rig.created(NAME);

        let logs = rig.as_secret(Method::GET, &of(LOGS_PATH, NAME), None);
        let missing = rig.as_secret(Method::GET, &of(LOGS_PATH, OTHER_NAME), None);

        assert_eq!(logs.status, StatusCode::OK, "{}", logs.body);
        assert_eq!(json_of(&logs), json!({ "output": "", "truncated": false }));
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
        assert_eq!(json_of(&missing)[REASON_FIELD], REASON_NOT_FOUND);
    }

    #[test_case(b"\x1b[1;31mfailed\x1b[0m\n", "failed\n"; "colours")]
    #[test_case(b"10%\r50%\r100%\n", "100%\n"; "a_progress_line")]
    #[test_case(b"booted\r\n\x07ready\x1b]0;title\x07\n", "booted\nready\n"; "a_bell_and_a_title")]
    #[test_case(b"\tindented\n", "\tindented\n"; "a_tab")]
    fn logs_answer_plain_text(output: &[u8], plain: &str) {
        assert_eq!(plain_text(output), plain);
    }

    #[test]
    fn the_image_catalog_is_listed() {
        let rig = Rig::start();

        let images = rig.as_secret(Method::GET, IMAGES_PATH, None);

        assert_eq!(images.status, StatusCode::OK, "{}", images.body);
        assert!(!json_of(&images).as_array().unwrap().is_empty());
    }

    #[test]
    fn a_device_that_installs_an_installed_kernel_is_told_so() {
        let rig = Rig::start();
        let device = rig.server.device_token();

        let installed = rig.send(
            Method::POST,
            INSTALL_PATH,
            &device,
            Some(json!({ "consent": true })),
        );
        let runtime = rig.as_secret(Method::GET, RUNTIME_PATH, None);

        assert_eq!(installed.status, StatusCode::OK, "{}", installed.body);
        assert_eq!(json_of(&installed)["installed"], true);
        assert_eq!(
            json_of(&runtime),
            json!({ "installed": true, "install": { "state": "idle" } })
        );
    }

    #[test_case(false, false, StatusCode::FORBIDDEN, REASON_DEVICE_ONLY; "the_secret")]
    #[test_case(true, false, StatusCode::BAD_REQUEST, REASON_CONSENT_REQUIRED; "a_device_without_consent")]
    fn installing_the_kernel_is_refused_to(
        device: bool,
        consent: bool,
        status: StatusCode,
        reason: &str,
    ) {
        let rig = Rig::start();
        let bearer = match device {
            true => rig.server.device_token(),
            false => rig.server.server.secret().expose().to_owned(),
        };

        let refused = rig.send(
            Method::POST,
            INSTALL_PATH,
            &bearer,
            Some(json!({ "consent": consent })),
        );

        assert_eq!(refused.status, status, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], reason);
    }

    #[test_case(Principal::Cli, false; "the_command_line")]
    #[test_case(Principal::Hub(HubCaller { hub: HUB.to_owned(), on_behalf_of: None }), false; "a_hub")]
    #[test_case(Principal::Hub(HubCaller { hub: HUB.to_owned(), on_behalf_of: Some(Acting::Cli) }), false; "a_hub_for_its_command_line")]
    #[test_case(Principal::Hub(HubCaller { hub: HUB.to_owned(), on_behalf_of: Some(Acting::Device { id: DEVICE_ID.to_owned() }) }), true; "a_hub_for_a_device")]
    #[test_case(Principal::Device(DeviceId::try_from(DEVICE_ID.to_owned()).unwrap()), true; "a_device")]
    fn only_a_device_may_install_the_kernel(principal: Principal, allowed: bool) {
        assert_eq!(device_only(&principal).is_ok(), allowed);
    }

    #[test_case(TerminalRefusal::OutsideRoots(PathBuf::from(GUEST_ROOT)), StatusCode::FORBIDDEN, REASON_OUTSIDE_ROOTS; "outside_roots")]
    #[test_case(TerminalRefusal::TooMany, StatusCode::TOO_MANY_REQUESTS, REASON_TOO_MANY_TERMINALS; "too_many")]
    #[test_case(TerminalRefusal::LeftRunning, StatusCode::SERVICE_UNAVAILABLE, REASON_TOO_MANY_TERMINALS; "left_running")]
    #[test_case(TerminalRefusal::Stopping, StatusCode::SERVICE_UNAVAILABLE, REASON_STOPPING; "stopping")]
    #[test_case(TerminalRefusal::BadSize, StatusCode::BAD_REQUEST, REASON_INVALID; "a_bad_size")]
    #[test_case(TerminalRefusal::NoExecutable, StatusCode::INTERNAL_SERVER_ERROR, REASON_FAILED; "a_failure")]
    fn a_terminal_refusal_keeps_its_status_with_a_reason(
        refusal: TerminalRefusal,
        status: StatusCode,
        reason: &str,
    ) {
        assert_eq!(
            ComputerRefusal::Terminal(refusal).status_and_reason(),
            (status, reason)
        );
    }

    #[test]
    fn a_terminal_in_a_computer_echoes_what_is_typed_and_closes() {
        let rig = Rig::start();
        rig.created(NAME);

        let (info, mut socket) = rig.open_terminal(NAME);
        assert_eq!(info["computer"], NAME);
        assert_eq!(info["cwd"], GUEST_ROOT);
        let id = &info["id"];
        assert_eq!(rig.terminals(), json!([info]));
        let echoed = rig.server.block_on(async {
            let typed = [&[OUTPUT_TAG], TYPED.as_bytes()].concat();
            socket.send(Message::binary(typed)).await.unwrap();
            let mut output = Vec::new();
            time::timeout(WAIT, async {
                while !String::from_utf8_lossy(&output).contains(TYPED) {
                    match socket.next().await {
                        Some(Ok(Message::Binary(frame))) if frame[0] == OUTPUT_TAG => {
                            output.extend_from_slice(&frame[1..]);
                        }
                        Some(Ok(_)) => {}
                        None | Some(Err(_)) => return false,
                    }
                }
                true
            })
            .await
            .unwrap_or(false)
        });
        let size = json!({
            "cols": COLS, "rows": ROWS,
            "cellWidth": 0.0, "cellHeight": 0.0, "pixelWidth": 0.0, "pixelHeight": 0.0,
        });
        let resized = rig.as_secret(Method::PUT, &of_terminal(TERMINAL_PATH, id), Some(size));
        let closed = rig.as_secret(Method::DELETE, &of_terminal(TERMINAL_PATH, id), None);

        assert!(echoed);
        assert_eq!(resized.status, StatusCode::NO_CONTENT, "{}", resized.body);
        assert_eq!(closed.status, StatusCode::NO_CONTENT, "{}", closed.body);
        assert!(rig.closes(&mut socket));
    }

    #[test]
    fn a_computer_that_stops_under_a_terminal_ends_it() {
        let rig = Rig::start();
        rig.created(NAME);
        let (info, mut socket) = rig.open_terminal(NAME);

        let stopped = rig.as_secret(Method::POST, &of(STOP_PATH, NAME), None);

        assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
        assert!(rig.closes(&mut socket));
        assert_eq!(rig.terminals()[0]["id"], info["id"]);
        assert_eq!(rig.terminals()[0]["exited"], true);
    }

    #[test]
    fn a_stopped_computer_opens_no_terminal() {
        let rig = Rig::start();
        rig.created(NAME);
        rig.as_secret(Method::POST, &of(STOP_PATH, NAME), None);

        let refused = rig.as_secret(Method::POST, &of(TERMINALS_PATH, NAME), None);

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], REASON_NOT_RUNNING);
    }
}
