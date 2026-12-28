//! A node's computers over its API: list, create, start, stop and remove them, read their
//! logs, the image catalog, the guest kernel and its consent download, and terminals inside
//! them, which the terminal routes then serve as any other. Each refusal answers
//! `{error, reason}`. Each change and each terminal start runs in a task of its own, which a
//! dropped request does not cancel.

mod agent;
mod asker;
mod codrive;
mod desktop;
mod firewall;
mod launches;
pub(crate) mod nodes;
mod observe;
#[cfg(test)]
mod parity;
mod relay;
mod service;
#[cfg(test)]
pub(crate) mod space_tests;
mod streams;
mod templates;
mod transfer;
pub(crate) mod transfers;
mod unavailable;
mod update_log;
mod updates;
mod viewer;
mod websites;
mod windows;

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use base64::DecodeError;
use caudra_agent::tools::native::computer::wire::{
    MAX_CLIPBOARD_BYTES, MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES, MIN_EXEC_TIMEOUT_SECS,
};
use caudra_computer::archive::ArchiveError;
use caudra_computer::backend::ComputerState;
use caudra_computer::backend::{BackendError, Resize, ResizeEffect, Size, SizeField};
use caudra_computer::catalog::CatalogError;
use caudra_computer::desktop::DesktopError;
use caudra_computer::desktop::a11y::A11yError;
use caudra_computer::desktop::control::HoldError;
use caudra_computer::desktop::shots::ShotError;
use caudra_computer::firewall::Policy;
use caudra_computer::machine::Machine;
use caudra_computer::microsandbox::OpenError;
use caudra_computer::progress::Progress;
use caudra_computer::registry::{
    AGENT_CREATOR, AdminAccess, Computer, CreateRequest, DesktopState, LifecycleView,
    NetworkDevice, RegistryError, ResizePolicy, USER_CREATOR, size_limits,
};
use caudra_computer::runtime::home::HomeError;
use caudra_computer::runtime::kernel::KernelError;
use caudra_config::computers::ComputerNetwork;
use caudra_config::limits::Refusal;
use caudra_link::Acting;
use caudra_link::control::ProcessKind;
use caudra_storage::computers::{ComputerStoreError, LifecycleError};
use caudra_storage::id::{ComputerId, SpaceId};
use http::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::task::JoinError;
use workcell_output_filter::{render_terminal, strip_escape_sequences};

use crate::auth::Principal;
use crate::instance::{ServiceHost, service_host};
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::spaces::{UNKNOWN_SPACE_KIND, unknown_space};
use crate::terminal::{Inside, TerminalInfo, TerminalRefusal};

pub(crate) use agent::{CALL_TIMEOUT, command_line_routes, reply};
#[cfg(test)]
pub(crate) use codrive::DESKTOP_ANOTHER_RUN;
#[cfg(debug_assertions)]
pub use desktop::desktop_clipboard;
pub(crate) use firewall::PATH as FIREWALLS_PATH;
#[cfg(debug_assertions)]
pub use observe::desktop_element_call;
use service::{ArchiveView, ImageView, RuntimeStatus};
pub(crate) use service::{ComputerService, NodeBuilds};
#[cfg(test)]
pub(crate) use templates::{INITIAL_HOME_PATH, PATH as TEMPLATES_PATH};
#[cfg(test)]
pub(crate) use transfer::MIRRORS as NODE_MIRRORS;
pub(crate) use unavailable::{COMPUTERS_PATH, DESKTOP_TICKET_PATH};
use unavailable::{ErrorReply, REASON_UNAVAILABLE, UNAVAILABLE_MESSAGE};
#[cfg(test)]
pub(crate) use viewer::{DESKTOP_CONNECT_PATH, DESKTOP_PROTOCOL};

pub(crate) const COMPUTER_PATH: &str = "/computers/{name}";
pub(crate) const START_PATH: &str = "/computers/{name}/start";
const CANCEL_PATH: &str = "/computers/{name}/cancel";
const RETRY_PATH: &str = "/computers/{name}/retry";
pub(crate) const STOP_PATH: &str = "/computers/{name}/stop";
const LOGS_PATH: &str = "/computers/{name}/logs";
pub(crate) const TERMINALS_PATH: &str = "/computers/{name}/terminals";
pub(crate) const SIZE_PATH: &str = "/computers/{name}/size";
pub(crate) const SIZE_PLAN_PATH: &str = "/computers/{name}/size/plan";
#[cfg(test)]
pub(crate) const NAME_PLACEHOLDER: &str = "{name}";
/// This and [`RUNTIME_PATH`] sit where a computer's name would, which
/// [`caudra_computer::name::RESERVED_NAMES`] keeps from naming one.
pub(crate) const IMAGES_PATH: &str = "/computers/images";
const RUNTIME_PATH: &str = "/computers/runtime";
const INSTALL_PATH: &str = "/computers/runtime/install";
const FAILED_PATH: &str = "/computers/runtime/failed/{id}";
const INSPECT_PATH: &str = "/computers/images/inspect";
/// Room for a create's name, image reference and project.
const BODY_LIMIT: usize = 16 * 1024;
const MISSING_STATE: &str = "missing";
pub(crate) const CREATING_STATE: &str = "creating";
const DEFAULT_LOG_BYTES: usize = 64 * 1024;
const MAX_LOG_BYTES: usize = 1024 * 1024;
/// Where a terminal starts in a computer whose image names no user.
const GUEST_ROOT: &str = "/";

const REASON_RUNTIME_MISSING: &str = "runtime_missing";
const REASON_CONSENT_REQUIRED: &str = "consent_required";
const REASON_DEVICE_ONLY: &str = "device_only";
const REASON_INSTALLING: &str = "installing";
const REASON_CANCELLED: &str = "cancelled";
const REASON_CREATING: &str = "creating";
const REASON_BUSY: &str = "busy";
const REASON_IMAGE_UNAVAILABLE: &str = "image_unavailable";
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
const REASON_CHANGED: &str = "changed";
const REASON_HUB_MANAGED: &str = "hub_managed";
const REASON_DETACHED: &str = "detached";
const REASON_NEEDS_RESTART: &str = "needs_restart";
const REASON_ROLLED_BACK: &str = "rolled_back";
const REASON_RESTART_FAILED: &str = "restart_failed";
const REASON_CHANGED_WHILE_RESTARTING: &str = "changed_while_restarting";

#[derive(Debug, Error)]
pub(crate) enum ComputerRefusal {
    #[error("{UNAVAILABLE_MESSAGE}")]
    Unavailable,
    #[error(transparent)]
    Registry(RegistryError),
    #[error("{0}")]
    UnknownSpace(String),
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
    #[error("only a signed-in device can do this")]
    DeviceOnly,
    #[error("the kernel is already downloading")]
    Installing,
    #[error(transparent)]
    Archive(#[from] ArchiveError),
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
    #[error(transparent)]
    Space(#[from] Refusal),
}

impl From<RegistryError> for ComputerRefusal {
    fn from(error: RegistryError) -> Self {
        let unknown = match &error {
            RegistryError::Store(ComputerStoreError::Space(error)) => unknown_space(error),
            _ => None,
        };
        match unknown {
            Some(refusal) => Self::UnknownSpace(refusal),
            None => Self::Registry(error),
        }
    }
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
            Self::Space(_) => (StatusCode::FORBIDDEN, REASON_INVALID),
            Self::UnknownSpace(_) => (StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND),
            Self::Installing => (StatusCode::CONFLICT, REASON_INSTALLING),
            Self::Archive(_) => (StatusCode::BAD_REQUEST, REASON_INVALID),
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
                | DesktopError::Size(..)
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
        | RegistryError::Archive(_)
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
        RegistryError::Cancelled(_) | RegistryError::Backend(BackendError::Cancelled(_)) => {
            (StatusCode::CONFLICT, REASON_CANCELLED)
        }
        RegistryError::Creating(_) => (StatusCode::CONFLICT, REASON_CREATING),
        RegistryError::Busy(_) => (StatusCode::CONFLICT, REASON_BUSY),
        RegistryError::TransferCommitted => (StatusCode::CONFLICT, REASON_CHANGED),
        RegistryError::Lifecycle(error) => match error.as_ref() {
            LifecycleError::Store(_) => (StatusCode::INTERNAL_SERVER_ERROR, REASON_FAILED),
            LifecycleError::Missing { .. } => (StatusCode::NOT_FOUND, REASON_NOT_FOUND),
            LifecycleError::NameTaken { .. } => (StatusCode::CONFLICT, REASON_NAME_TAKEN),
            LifecycleError::Busy { .. } => (StatusCode::CONFLICT, REASON_BUSY),
            LifecycleError::Kind { .. } => (StatusCode::BAD_REQUEST, REASON_INVALID),
            LifecycleError::Changed(_)
            | LifecycleError::State { .. }
            | LifecycleError::Unpublished(_)
            | LifecycleError::Referenced(_) => (StatusCode::CONFLICT, REASON_CHANGED),
            LifecycleError::HubProfile(_) | LifecycleError::StillOnHub(_) => {
                (StatusCode::CONFLICT, REASON_HUB_MANAGED)
            }
            LifecycleError::DetachedProfile(_) => (StatusCode::CONFLICT, REASON_DETACHED),
        },
        RegistryError::Replaced(_) => (StatusCode::CONFLICT, REASON_INVALID),
        RegistryError::NoDesktop(_) | RegistryError::DesktopUnpublished(_) => {
            (StatusCode::CONFLICT, REASON_NO_DESKTOP)
        }
        RegistryError::TooManyRunning { .. } => (StatusCode::CONFLICT, REASON_TOO_MANY_RUNNING),
        RegistryError::SizeChanged { .. } => (StatusCode::CONFLICT, REASON_CHANGED),
        RegistryError::NeedsRestart(_) => (StatusCode::CONFLICT, REASON_NEEDS_RESTART),
        RegistryError::ChangedWhileRestarting { .. } => {
            (StatusCode::CONFLICT, REASON_CHANGED_WHILE_RESTARTING)
        }
        RegistryError::RolledBack { .. } => (StatusCode::INTERNAL_SERVER_ERROR, REASON_ROLLED_BACK),
        RegistryError::RestartFailed { .. } => {
            (StatusCode::INTERNAL_SERVER_ERROR, REASON_RESTART_FAILED)
        }
        RegistryError::Backend(BackendError::ImageNotFound(_)) => {
            (StatusCode::NOT_FOUND, REASON_IMAGE_NOT_FOUND)
        }
        RegistryError::Unavailable(_)
        | RegistryError::Backend(BackendError::ImageRefused { .. }) => {
            (StatusCode::NOT_FOUND, REASON_IMAGE_UNAVAILABLE)
        }
        RegistryError::Backend(BackendError::RegistryBusy(_)) => {
            (StatusCode::SERVICE_UNAVAILABLE, REASON_FAILED)
        }
        RegistryError::Backend(BackendError::TimedOut(_)) => {
            (StatusCode::GATEWAY_TIMEOUT, REASON_TIMED_OUT)
        }
        RegistryError::Store(ComputerStoreError::Session(_) | ComputerStoreError::Space(_))
        | RegistryError::Backend(
            BackendError::SpawnFailed(_) | BackendError::Kvm(_) | BackendError::Runtime(_),
        )
        | RegistryError::Catalog(_)
        | RegistryError::Settings { .. }
        | RegistryError::Secret(_)
        | RegistryError::DesktopPort(_)
        | RegistryError::CapacityLock { .. }
        | RegistryError::OperationLock { .. }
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
    lifecycle: LifecycleView,
    #[serde(skip_serializing_if = "Option::is_none")]
    home_gib: Option<u32>,
    image: &'a str,
    image_id: Option<&'a str>,
    image_digest: Option<&'a str>,
    /// `creating` while this server creates it, `missing` when the backend lost its VM.
    state: &'static str,
    /// While this server creates it, how that goes.
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<&'a Progress>,
    /// The size it runs with, or starts with when stopped.
    cpus: u32,
    memory_mib: u32,
    disk_gib: u32,
    /// The size saved for its next start, when that differs from the one it runs with.
    next_start: Option<Size>,
    /// Counts each change of its size, which a change names to be refused when another came
    /// first.
    revision: u64,
    network: NetworkDevice,
    project: Option<&'a str>,
    created_by: &'a str,
    created_ms: u64,
    used_ms: u64,
    capabilities: CapabilitiesView<'a>,
    /// Whether programs running as its user may become root. A draft's passes to the versions
    /// sealed from it next.
    admin: AdminAccess,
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

impl ComputerView<'_> {
    /// The computer as another space sees it that it is shared with: without the folder, the
    /// session, the clone and the machine it has to do with.
    fn shared(self) -> Self {
        Self {
            project: None,
            created_by: match self.created_by {
                USER_CREATOR => USER_CREATOR,
                _ => AGENT_CREATOR,
            },
            lifecycle: LifecycleView {
                pending_clone: None,
                transferring_to: None,
                ..self.lifecycle
            },
            ..self
        }
    }
}

/// What the computer's image declares it offers.
#[derive(Serialize)]
struct CapabilitiesView<'a> {
    desktop: bool,
    a11y: bool,
    user: Option<&'a str>,
    /// The memory its image recommends, which it runs with less of only with a warning.
    #[serde(skip_serializing_if = "Option::is_none")]
    recommended_memory_mib: Option<u32>,
}

impl<'a> From<&'a Computer> for ComputerView<'a> {
    fn from(computer: &'a Computer) -> Self {
        let (record, settings) = (&computer.record, &computer.settings);
        let size = computer.size();
        Self {
            name: &record.name,
            id: &record.id,
            lifecycle: LifecycleView::from(&computer.lifecycle),
            home_gib: settings.home_gib,
            image: &record.image_ref,
            image_id: settings.image_id.as_deref(),
            image_digest: record.image_digest.as_deref(),
            state: match (&computer.progress, computer.state) {
                (Some(_), _) => CREATING_STATE,
                (None, Some(state)) => state.as_str(),
                (None, None) => MISSING_STATE,
            },
            progress: computer.progress.as_ref(),
            cpus: size.cpus,
            memory_mib: size.memory_mib,
            disk_gib: size.disk_gib,
            next_start: computer.next_start(),
            revision: settings.revision,
            network: computer.network_device(),
            project: record.project.as_deref(),
            created_by: &record.created_by,
            created_ms: record.created_ms,
            used_ms: record.used_ms,
            capabilities: CapabilitiesView {
                desktop: settings.capabilities.has_desktop(),
                a11y: settings.capabilities.a11y.is_some(),
                user: settings.capabilities.user.as_deref(),
                recommended_memory_mib: computer.recommended_memory_mib,
            },
            admin: settings.admin,
            desktop: computer.desktop.as_ref().map(DesktopView::from),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StartingNetwork {
    Device(ComputerNetwork),
    Firewall(Policy),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    name: String,
    /// A catalog id or an OCI reference.
    image: String,
    cpus: Option<u32>,
    memory_mib: Option<u32>,
    disk_gib: Option<u32>,
    network: Option<StartingNetwork>,
    project: Option<String>,
    /// The space it belongs to, General when unset.
    space: Option<SpaceId>,
    /// An image archive on this server's machine to load first, its first image named `image`.
    archive: Option<PathBuf>,
    #[serde(default)]
    admin: AdminAccess,
}

#[derive(Deserialize)]
struct PlanBody {
    id: ComputerId,
    #[serde(flatten)]
    resize: Resize,
}

#[derive(Deserialize)]
struct ResizeBody {
    id: ComputerId,
    /// The revision of the size the change was made from.
    revision: u64,
    #[serde(flatten)]
    resize: Resize,
    #[serde(default)]
    policy: ResizePolicy,
}

/// What a change of a computer's size would do, and what it weighs against.
#[derive(Serialize)]
struct SizePlanView {
    /// The size its next start takes now.
    size: Size,
    revision: u64,
    running: bool,
    effects: Vec<EffectView>,
    conflicts: Vec<String>,
    machine: Option<Machine>,
    /// What the other running computers take of the machine.
    in_use: InUse,
    limits: Size,
    /// What a restart of it now would interrupt.
    interrupts: Interrupts,
}

#[derive(Serialize)]
struct EffectView {
    field: SizeField,
    effect: ResizeEffect,
}

#[derive(Default, Serialize)]
struct InUse {
    cpus: u32,
    memory_mib: u32,
}

#[derive(Default, Serialize)]
struct Interrupts {
    terminals: usize,
    /// Someone watches its desktop.
    desktop: bool,
    /// The agent session that works in it.
    session: Option<SessionView>,
}

#[derive(Serialize)]
struct SessionView {
    id: String,
    title: Option<String>,
}

#[derive(Deserialize)]
struct TargetQuery {
    id: Option<ComputerId>,
    boot: Option<u64>,
}

#[derive(Deserialize)]
struct RemoveQuery {
    id: Option<ComputerId>,
    boot: Option<u64>,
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
struct InspectBody {
    /// An absolute path on this server's machine.
    archive: PathBuf,
}

#[derive(Deserialize)]
struct InstallBody {
    #[serde(default)]
    consent: bool,
}

/// The routes a device token or the secret opens.
pub(crate) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .merge(transfer::routes())
        .route(COMPUTERS_PATH, get(list).post(create))
        .route(templates::PATH, get(templates::list).post(templates::apply))
        .route(
            templates::INITIAL_HOME_PATH,
            post(templates::initial_home)
                .layer(DefaultBodyLimit::max(templates::INITIAL_HOME_LIMIT)),
        )
        .route(launches::PATH, post(launches::apply))
        .route(nodes::PATH, post(nodes::apply))
        .route(updates::PATH, post(updates::apply))
        .route(firewall::PATH, get(firewall::list).post(firewall::apply))
        .route(IMAGES_PATH, get(images))
        .route(INSPECT_PATH, post(inspect))
        .route(RUNTIME_PATH, get(runtime))
        .route(INSTALL_PATH, post(install))
        .route(FAILED_PATH, delete(dismiss))
        .route(COMPUTER_PATH, get(computer).delete(remove))
        .route(START_PATH, post(start))
        .route(CANCEL_PATH, post(cancel))
        .route(RETRY_PATH, post(retry))
        .route(STOP_PATH, post(stop))
        .route(LOGS_PATH, get(logs))
        .route(TERMINALS_PATH, post(open_terminal))
        .route(SIZE_PLAN_PATH, post(plan_size))
        .route(SIZE_PATH, post(resize))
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

fn versioned<T: DeserializeOwned>(
    mut body: Value,
    protocol: u32,
    message: &str,
) -> Result<T, ComputerRefusal> {
    if body
        .as_object_mut()
        .and_then(|object| object.remove("protocol"))
        != Some(protocol.into())
    {
        return Err(ComputerRefusal::Request {
            status: StatusCode::CONFLICT,
            message: message.to_owned(),
        });
    }
    serde_json::from_value(body).map_err(|error| ComputerRefusal::Request {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        message: error.to_string(),
    })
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

/// Starts creating and booting a computer for the person using the page, and answers once it
/// lists as being created.
async fn create(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<CreateBody>, JsonRejection>,
) -> Result<(StatusCode, Response), ComputerRefusal> {
    let Json(body) = body?;
    let service = service(&state)?;
    let (network, firewall) = match body.network {
        Some(StartingNetwork::Device(device)) => (Some(device), None),
        Some(StartingNetwork::Firewall(policy)) => (None, Some(policy)),
        None => (None, None),
    };
    let request = CreateRequest {
        name: body.name,
        image: body.image,
        cpus: body.cpus,
        memory_mib: body.memory_mib,
        disk_gib: body.disk_gib,
        network,
        firewall,
        project: body.project,
        space: body.space,
        created_by: USER_CREATOR.to_owned(),
        archive: body.archive,
        admin: body.admin,
    };
    accepted(service.begin_create(request).await?)
}

fn accepted(computer: Computer) -> Result<(StatusCode, Response), ComputerRefusal> {
    Ok((
        StatusCode::ACCEPTED,
        Json(ComputerView::from(&computer)).into_response(),
    ))
}

/// Creates and boots a computer, answering once it runs.
async fn created(
    service: &Arc<ComputerService>,
    request: CreateRequest,
) -> Result<Computer, ComputerRefusal> {
    service
        .mutate(|computers| async move { Ok(computers.create(request).await?) })
        .await
}

/// Creates again, with the same settings, a computer whose create failed.
async fn retry(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<(StatusCode, Response), ComputerRefusal> {
    accepted(service(&state)?.retry_create(name).await?)
}

/// Cancels the create of a computer, which forgets it.
async fn cancel(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?.cancel_create(name).await?;
    Ok(StatusCode::NO_CONTENT)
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
    query: Result<Query<TargetQuery>, QueryRejection>,
) -> Result<Response, ComputerRefusal> {
    let Query(target) = query?;
    Ok(
        match started(service(&state)?, name, target.id, target.boot).await? {
            Some(computer) => Json(ComputerView::from(&computer)).into_response(),
            None => StatusCode::NO_CONTENT.into_response(),
        },
    )
}

/// Starts computer `name`, refused when `expected` names another computer. `None` when it
/// started and its settings are unreadable, so it cannot be shown.
async fn started(
    service: &Arc<ComputerService>,
    name: String,
    expected: Option<ComputerId>,
    boot: Option<u64>,
) -> Result<Option<Computer>, ComputerRefusal> {
    service
        .mutate(move |computers| async move {
            computers.start_at(&name, expected.as_ref(), boot).await?;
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
    query: Result<Query<TargetQuery>, QueryRejection>,
) -> Result<Response, ComputerRefusal> {
    let Query(target) = query?;
    let computer = stopped(service(&state)?, name, target.id, target.boot).await?;
    Ok(Json(ComputerView::from(&computer)).into_response())
}

async fn stopped(
    service: &Arc<ComputerService>,
    name: String,
    expected: Option<ComputerId>,
    boot: Option<u64>,
) -> Result<Computer, ComputerRefusal> {
    let computer = service
        .mutate(move |computers| async move {
            computers.stop_at(&name, expected.as_ref(), boot).await?;
            Ok(computers.get(&name).await?)
        })
        .await?;
    service.desktops().close(computer.record.id);
    service.codrives().forget(computer.record.id);
    Ok(computer)
}

/// What changing computer `name`'s size would do, with the machine, what the other running
/// computers use of it, and what a restart would interrupt.
async fn plan_size(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    body: Result<Json<PlanBody>, JsonRejection>,
) -> Result<Json<SizePlanView>, ComputerRefusal> {
    let Json(PlanBody { id, resize }) = body?;
    let service = service(&state)?;
    let computers = service.computers().await?;
    let plan = computers.plan_resize(&name, Some(&id), resize).await?;
    let in_use = service
        .list()
        .await?
        .iter()
        .filter(|computer| {
            computer.record.id != id && computer.state.is_some_and(ComputerState::is_up)
        })
        .map(Computer::size)
        .fold(InUse::default(), |used, size| InUse {
            cpus: used.cpus + size.cpus,
            memory_mib: used.memory_mib + size.memory_mib,
        });
    let interrupts = match plan.running {
        true => interrupts(&state, service, id).await,
        false => Interrupts::default(),
    };
    Ok(Json(SizePlanView {
        size: plan.size,
        revision: plan.revision,
        running: plan.running,
        effects: plan
            .effects
            .into_iter()
            .map(|(field, effect)| EffectView { field, effect })
            .collect(),
        conflicts: plan.conflicts,
        machine: computers.machine(),
        in_use,
        limits: size_limits(computers.config()),
        interrupts,
    }))
}

/// What restarting running computer `computer` would interrupt: its terminals, a desktop
/// someone watches, and the agent session that drives its desktop or opened a terminal in it.
async fn interrupts(
    state: &NodeState,
    service: &Arc<ComputerService>,
    computer: ComputerId,
) -> Interrupts {
    let openers = state.terminals.openers_inside(computer);
    let session = service
        .codrives()
        .driver(computer)
        .or_else(|| openers.iter().flatten().next().cloned());
    let session = match session {
        Some(id) => {
            let titled = Arc::clone(service);
            let session = id.clone();
            let title = spawn_blocking(move || titled.session_title(&session))
                .await
                .ok()
                .flatten();
            Some(SessionView { id, title })
        }
        None => None,
    };
    Interrupts {
        terminals: openers.len(),
        desktop: service.streams().viewed(computer),
        session,
    }
}

/// Changes a computer's size as its policy says, answering once the record holds the size
/// the computer then has.
async fn resize(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    body: Result<Json<ResizeBody>, JsonRejection>,
) -> Result<Response, ComputerRefusal> {
    let Json(ResizeBody {
        id,
        revision,
        resize,
        policy,
    }) = body?;
    let service = service(&state)?;
    let resized = service
        .mutate(move |computers| async move {
            Ok(computers
                .resize(&name, Some(&id), Some(revision), resize, policy)
                .await?)
        })
        .await;
    if policy == ResizePolicy::Restart && restarted(&resized) {
        service.desktops().close(id);
        service.codrives().forget(id);
    }
    Ok(Json(ComputerView::from(&resized?)).into_response())
}

/// Whether a resize that answered `resized` restarted the computer, whether or not it started
/// again.
fn restarted(resized: &Result<Computer, ComputerRefusal>) -> bool {
    matches!(
        resized,
        Ok(_)
            | Err(ComputerRefusal::Registry(
                RegistryError::RolledBack { .. }
                    | RegistryError::RestartFailed { .. }
                    | RegistryError::ChangedWhileRestarting { .. }
            ))
    )
}

/// Removes computer `name` and its disk, refused when `expected` names another computer.
async fn removed(
    service: &Arc<ComputerService>,
    name: String,
    stop: bool,
    expected: Option<ComputerId>,
    boot: Option<u64>,
) -> Result<(), ComputerRefusal> {
    let computer = service
        .mutate(move |computers| async move {
            Ok(computers
                .remove_at(&name, stop, expected.as_ref(), boot)
                .await?)
        })
        .await?;
    service.desktops().remove(computer);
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
    removed(service(&state)?, name, query.stop, query.id, query.boot).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Dismisses failed create `id`, which touches no computer, whatever its name names now.
async fn dismiss(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ComputerRefusal> {
    let dismissed = id
        .parse::<ComputerId>()
        .is_ok_and(|parsed| service(&state).is_ok_and(|service| service.dismiss_failed(parsed)));
    match dismissed {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(ComputerStoreError::Unknown(id).into()),
    }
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

/// The images a computer may start from, the built-in catalog and `[computers] images`, and
/// whether each is on this machine, downloads, or is unavailable.
async fn images(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Vec<ImageView>>, ComputerRefusal> {
    Ok(Json(service(&state)?.images().await?))
}

/// What an image archive on this server's machine holds, and the catalog image it is.
async fn inspect(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<InspectBody>, JsonRejection>,
) -> Result<Json<ArchiveView>, ComputerRefusal> {
    let Json(InspectBody { archive }) = body?;
    Ok(Json(service(&state)?.inspect_archive(archive).await?))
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
    body: Option<Json<AdminTerminal>>,
) -> Result<(StatusCode, Json<TerminalInfo>), ComputerRefusal> {
    let (expected, admin) = match body {
        Some(Json(request)) if request.admin => (Some(request.id), Some(request.boot)),
        Some(_) => {
            return Err(RegistryError::Invalid(
                "choose the administrator terminal on a template draft".to_owned(),
            )
            .into());
        }
        None => (None, None),
    };
    Ok((
        StatusCode::CREATED,
        Json(terminal_in(state, name, expected, None, admin, admin.is_some()).await?),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdminTerminal {
    admin: bool,
    id: ComputerId,
    boot: u64,
}

/// Opens a terminal in computer `name` for `opener`, refused when `expected` names another
/// computer. The terminal keeps the ID of the computer it opened in.
async fn terminal_in(
    state: Arc<NodeState>,
    name: String,
    expected: Option<ComputerId>,
    opener: Option<String>,
    boot: Option<u64>,
    admin: bool,
) -> Result<TerminalInfo, ComputerRefusal> {
    tokio::spawn(async move {
        let computers = service(&state)?.computers().await?;
        let computer = computers.get(&name).await?;
        let cwd = if admin {
            GUEST_ROOT.to_owned()
        } else {
            computer
                .settings
                .home()
                .unwrap_or_else(|| GUEST_ROOT.to_owned())
        };
        let id = computer.record.id;
        let boot = boot.unwrap_or(computer.lifecycle.boot);
        let inside = Inside {
            name: name.clone(),
            id,
            boot,
            opener,
        };
        state
            .terminals
            .start_in_computer(inside, cwd, |spec| async move {
                let expected = expected.unwrap_or(id);
                let job = computers
                    .start_pty_at(&name, spec, Some(&expected), Some(boot), admin)
                    .await?;
                Ok::<_, ComputerRefusal>(job)
            })
            .await
    })
    .await?
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use axum::body::{Body, to_bytes};
    use caudra_computer::archive::write_test_archive;
    use caudra_computer::backend::{Command, ImageInfo};
    use caudra_computer::catalog::USER_LABEL;
    use caudra_computer::fake::{
        CannedExec, FAILED_CREATE, FAKE_MACHINE_CPUS, FAKE_MACHINE_MEMORY_MIB, OUT_OF_MEMORY,
    };
    use caudra_computer::name::RESERVED_NAMES;
    use caudra_computer::progress::Phase;
    use caudra_computer::registry::TRANSFER_PROTOCOL;
    use caudra_computer::registry::transfer::{ExportTicket, ImportTicket};
    use caudra_computer::registry::{
        MAX_PROJECT_BYTES, TEMPLATE_PROTOCOL, UNSUPPORTED_ACCOUNT, UPDATE_DIRECT, update_command,
    };
    use caudra_config::ComputersConfig;
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL};
    use futures_util::{SinkExt, StreamExt};
    use http::Method;
    use http::Request as HttpRequest;
    use http::header::{CACHE_CONTROL, CONTENT_TYPE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
    use http::header::{CONTENT_RANGE, RANGE};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::net::TcpStream;
    use tokio::time;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::{WebSocketStream, client_async};
    use tokio_util::sync::CancellationToken;

    use super::relay::{Relay, RelayError};
    use super::service::FAKE_NODE_DIGEST;
    use super::transfer::{EXPORTS, IMPORTS};
    use super::*;
    use crate::Access;
    use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
    use crate::auth::HubCaller;
    use crate::devices::DeviceId;
    use crate::link::Selection;
    use crate::node::{Caller, NodeLookup, SELF_NODE};
    use crate::routes::NO_STORE;
    use crate::terminal::{
        OUTPUT_TAG, TERMINAL_CONNECT_PATH, TERMINAL_PATH, TERMINAL_PROTOCOL, TERMINAL_TICKET_PATH,
        TERMINALS_PATH as OWN_TERMINALS_PATH,
    };
    use crate::test_server::{RAW_MODE, Reply, TestServer, self_path, terminal_hello};
    use caudra_link::NodeId;
    use caudra_storage::computers::ComputerStore;

    const NAME: &str = "dev";
    const OTHER_NAME: &str = "other";
    const NOT_A_NAME: &str = "Not A Name";
    const IMAGE: &str = "docker.io/library/debian:stable";
    const IMAGE_USER: &str = "ubuntu";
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
    const POLL: Duration = Duration::from_millis(20);
    const ARCHIVE: &str = "image.tar";
    const CATALOG_ID: &str = "dev-ubuntu";
    const DESKTOP_BASE: &str = "desktop-ubuntu";
    const ARCHIVED_IMAGE: &str = "caudra/computer-dev-ubuntu:local";
    const ARCHIVED_TITLE: &str = "Ubuntu for development";
    const LOCAL: &str = "local";
    const CPUS: u32 = 2;
    const MEMORY_MIB: u32 = 4096;
    const DISK_GIB: u32 = 16;
    const LIVE_CPUS: u32 = 4;
    const RESTART_CPUS: u32 = FAKE_MACHINE_CPUS + 4;
    const LIVE_MEMORY_MIB: u32 = 6144;
    const UNBOOTABLE_MEMORY_MIB: u32 = FAKE_MACHINE_MEMORY_MIB + 32 * 1024;
    const GROWN_DISK_GIB: u32 = 32;
    const SMALLER_DISK_GIB: u32 = 8;
    const STALE_REVISION: u64 = 5;
    const NOW: &str = "now";
    const NEXT_START: &str = "next_start";
    const RESTART: &str = "restart";
    const DISK_ONLY_GROWS: &str = "a computer's disk only grows";
    const UPGRADE_LINE: &str = "Unpacking libc6";
    const SPACE: &str = "Release";
    const PROGRAM: &str = "true";
    /// The computers of [`makers`] and what they are made from all run at once.
    const ROOM: u32 = 8;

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

        /// A server that runs [`ROOM`] computers at a time.
        fn roomy() -> Self {
            let computers = ComputersConfig {
                max_running: ROOM,
                ..ComputersConfig::default()
            };
            Self {
                server: TestServer::start_with_access(Access {
                    computers,
                    ..Access::default()
                }),
            }
        }

        /// A new space next to General.
        fn space(&self) -> SpaceId {
            let database = SessionDatabase::open_state(&self.server.state_dir).unwrap();
            database.spaces().made(SPACE)
        }

        /// The space that `computer` belongs to.
        fn home(&self, computer: &Value) -> SpaceId {
            let store = ComputerStore::open(&self.server.state_dir).unwrap();
            let id = serde_json::from_value(computer["id"].clone()).unwrap();
            store.space(id).unwrap()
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

        /// Creates computer `name`, and answers it once the create ended.
        fn created(&self, name: &str) -> Value {
            let reply = self.create(json!({ "name": name, "image": IMAGE }));
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
            assert_eq!(json_of(&reply)["state"], CREATING_STATE);
            self.settled(name)
        }

        /// Creates computer [`NAME`] with [`CPUS`], [`MEMORY_MIB`] and [`DISK_GIB`], stopped
        /// when `running` is false.
        fn sized(&self, running: bool) -> Value {
            let size = json!({ "cpus": CPUS, "memory_mib": MEMORY_MIB, "disk_gib": DISK_GIB });
            let mut body = json!({ "name": NAME, "image": IMAGE });
            body.as_object_mut()
                .unwrap()
                .extend(size.as_object().unwrap().clone());
            let reply = self.create(body);
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
            let created = self.settled(NAME);
            if running {
                return created;
            }
            let stopped = self.as_secret(Method::POST, &of(STOP_PATH, NAME), None);
            assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
            json_of(&stopped)
        }

        /// Asks what `change` to `computer`'s size would do.
        fn planned(&self, computer: &Value, mut change: Value) -> Reply {
            change["id"] = computer["id"].clone();
            self.as_secret(Method::POST, &of(SIZE_PLAN_PATH, NAME), Some(change))
        }

        /// Changes `computer`'s size by `change` as `policy` says, from the revision it has.
        fn resized(&self, computer: &Value, mut change: Value, policy: &str) -> Reply {
            change["id"] = computer["id"].clone();
            change["revision"] = computer["revision"].clone();
            change["policy"] = json!(policy);
            self.as_secret(Method::POST, &of(SIZE_PATH, NAME), Some(change))
        }

        /// Computer `name` once it is no longer being created, within [`WAIT`], `null` when the
        /// create forgot it.
        fn settled(&self, name: &str) -> Value {
            let deadline = Instant::now() + WAIT;
            loop {
                let got = self.as_secret(Method::GET, &of(COMPUTER_PATH, name), None);
                let computer = match got.status {
                    StatusCode::NOT_FOUND => Value::Null,
                    _ => json_of(&got),
                };
                if computer["state"] != CREATING_STATE || Instant::now() > deadline {
                    return computer;
                }
                thread::sleep(POLL);
            }
        }

        /// A test archive of `CATALOG_ID` in `directory`.
        fn archive(&self, directory: &TempDir) -> PathBuf {
            let archive = directory.path().join(ARCHIVE);
            write_test_archive(&archive, ARCHIVED_IMAGE, ARCHIVED_TITLE).unwrap();
            archive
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

    #[test_case(false, false; "full")]
    #[test_case(true, false; "resumed")]
    #[test_case(false, true; "dropped_part_resumes_from_the_received_offset")]
    fn transfer_relay_streams_a_stopped_computer(resume: bool, dropped: bool) {
        let rig = Rig::start();
        let computer = rig.sized(false);
        let inventory = json_of(&rig.as_secret(Method::GET, IMPORTS, None));
        assert_eq!(inventory["protocol"], TRANSFER_PROTOCOL);
        let request = json!({"protocol":TRANSFER_PROTOCOL, "computer":computer["id"], "target_holds":inventory["target_holds"]});
        let reply = rig.as_secret(Method::POST, EXPORTS, Some(request));
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let export: ExportTicket = serde_json::from_str(&reply.body).unwrap();
        let reply = rig.as_secret(
            Method::POST,
            IMPORTS,
            Some(json!({"manifest":export.manifest})),
        );
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let ticket: ImportTicket = serde_json::from_str(&reply.body).unwrap();
        let part = &export.manifest.parts[0];
        let import = format!("{IMPORTS}/{}", ticket.import);
        let source = format!("{EXPORTS}/{}", export.export);
        rig.server.block_on(async {
            let state = rig.server.server.state.upgrade().unwrap();
            let NodeLookup::Found(node, _) =
                state.nodes.lookup(SELF_NODE, &Selection::default()).await
            else {
                unreachable!()
            };
            let caller = Caller {
                principal: Some(Principal::Cli),
                same_origin: true,
                session: None,
            };
            let agent = Caller {
                session: Some(SessionId::generate()),
                ..caller.clone()
            };
            let denied = HttpRequest::get(&import)
                .extension(agent)
                .body(Body::empty())
                .unwrap();
            assert_eq!(node.http(denied).await.status(), StatusCode::FORBIDDEN);
            let relay = Relay {
                source: node.as_ref(),
                export: export.export,
                target: node.as_ref(),
                import: ticket.import,
                caller: &caller,
                pause_send: None,
                truncate: dropped.then(Arc::default),
            };
            let get = |range: String| {
                HttpRequest::get(format!("{source}/parts/{}", part.name))
                    .extension(caller.clone())
                    .header(RANGE, range)
                    .body(Body::empty())
                    .unwrap()
            };
            let unsatisfiable = node.http(get(format!("bytes={}-", part.size))).await;
            assert_eq!(unsatisfiable.status(), StatusCode::RANGE_NOT_SATISFIABLE);
            if resume {
                let first = node.http(get("bytes=0-0".into())).await;
                assert_eq!(first.status(), StatusCode::PARTIAL_CONTENT);
                let byte = to_bytes(first.into_body(), 1).await.unwrap();
                let put = |body| {
                    HttpRequest::put(format!("{import}/parts/{}", part.name))
                        .extension(caller.clone())
                        .header(CONTENT_RANGE, format!("bytes 0-0/{}", part.size))
                        .body(body)
                        .unwrap()
                };
                assert_eq!(
                    node.http(put(Body::from("xx"))).await.status(),
                    StatusCode::BAD_REQUEST
                );
                assert_eq!(
                    node.http(put(Body::from(byte.clone()))).await.status(),
                    StatusCode::OK
                );
                assert_eq!(
                    node.http(put(Body::from(byte))).await.status(),
                    StatusCode::BAD_REQUEST
                );
            }
            let cancelled = CancellationToken::new();
            cancelled.cancel();
            assert!(matches!(
                relay.copy_part(part, &cancelled, |_, _| {}).await,
                Err(RelayError::Cancelled)
            ));
            let sent = Arc::new(AtomicU64::default());
            let observed = sent.clone();
            relay
                .copy_part(part, &CancellationToken::new(), move |n, _| {
                    observed.store(n, Ordering::Relaxed)
                })
                .await
                .unwrap();
            assert_eq!(sent.load(Ordering::Relaxed), part.size);
            if let Some(truncate) = &relay.truncate {
                let half = part.size / 2;
                assert!(half > 0);
                assert_eq!(*truncate.offsets.lock().unwrap(), [0, half]);
            }
        });
        let verified = rig.as_secret(Method::POST, &format!("{import}/verify"), None);
        assert_eq!(verified.status, StatusCode::OK, "{}", verified.body);
        assert_eq!(
            json_of(&verified)["capture"]["digest"],
            json!(export.manifest.snapshot)
        );
        assert_eq!(
            json_of(&rig.as_secret(Method::GET, &import, None))["verified"],
            true
        );
        for path in [import, source] {
            assert_eq!(
                rig.as_secret(Method::DELETE, &path, None).status,
                StatusCode::NO_CONTENT
            );
        }
        let backend = rig.server.server.computers().fake_backend().unwrap();
        assert_eq!(backend.captures(), Vec::<String>::new());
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

    #[test_case(true, json!([
        { "field": "cpus", "effect": "after_restart" },
        { "field": "memory_mib", "effect": "now" },
    ]), 1; "running")]
    #[test_case(false, json!([
        { "field": "cpus", "effect": "next_start" },
        { "field": "memory_mib", "effect": "next_start" },
    ]), 0; "stopped")]
    fn a_size_plan_says_when_each_change_takes_effect(
        running: bool,
        effects: Value,
        terminals: usize,
    ) {
        let rig = Rig::start();
        let computer = rig.sized(running);
        let _terminal = running.then(|| rig.open_terminal(NAME));

        let reply = rig.planned(
            &computer,
            json!({ "cpus": RESTART_CPUS, "memory_mib": LIVE_MEMORY_MIB }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let plan = json_of(&reply);
        assert_eq!(plan["effects"], effects);
        assert_eq!(plan["conflicts"], json!([]));
        assert_eq!(plan["running"], running);
        assert_eq!(plan["revision"], 0);
        assert_eq!(
            plan["size"],
            json!({ "cpus": CPUS, "memory_mib": MEMORY_MIB, "disk_gib": DISK_GIB })
        );
        assert_eq!(
            plan["machine"],
            json!({ "cpus": FAKE_MACHINE_CPUS, "memory_mib": FAKE_MACHINE_MEMORY_MIB })
        );
        assert_eq!(plan["in_use"], json!({ "cpus": 0, "memory_mib": 0 }));
        assert_eq!(plan["limits"]["cpus"], ComputersConfig::default().max_cpus);
        assert_eq!(
            plan["interrupts"],
            json!({ "terminals": terminals, "desktop": false, "session": null })
        );
    }

    #[test]
    fn a_size_plan_names_a_smaller_disk_as_a_conflict() {
        let rig = Rig::start();
        let computer = rig.sized(true);

        let reply = rig.planned(&computer, json!({ "disk_gib": SMALLER_DISK_GIB }));

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let plan = json_of(&reply);
        assert_eq!(plan["effects"], json!([]));
        assert!(
            plan["conflicts"][0]
                .as_str()
                .is_some_and(|conflict| conflict.contains(DISK_ONLY_GROWS)),
            "{plan}"
        );
    }

    #[test]
    fn a_stopped_computer_takes_its_new_size() {
        let rig = Rig::start();
        let computer = rig.sized(false);

        let reply = rig.resized(
            &computer,
            json!({ "cpus": LIVE_CPUS, "disk_gib": GROWN_DISK_GIB }),
            NOW,
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let resized = json_of(&reply);
        assert_eq!(resized["state"], STOPPED);
        assert_eq!(resized["cpus"], LIVE_CPUS);
        assert_eq!(resized["disk_gib"], GROWN_DISK_GIB);
        assert_eq!(resized["next_start"], Value::Null);
        assert_eq!(resized["revision"], 1);
    }

    #[test]
    fn a_running_computer_changes_live() {
        let rig = Rig::start();
        let computer = rig.sized(true);

        let reply = rig.resized(&computer, json!({ "cpus": LIVE_CPUS }), NOW);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let resized = json_of(&reply);
        assert_eq!(resized["state"], RUNNING);
        assert_eq!(resized["cpus"], LIVE_CPUS);
        assert_eq!(resized["next_start"], Value::Null);
    }

    #[test]
    fn a_size_saved_for_the_next_start_is_pending_while_it_runs() {
        let rig = Rig::start();
        let computer = rig.sized(true);

        let reply = rig.resized(&computer, json!({ "cpus": RESTART_CPUS }), NEXT_START);
        let got = json_of(&rig.as_secret(Method::GET, &of(COMPUTER_PATH, NAME), None));

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(json_of(&reply), got);
        assert_eq!(got["cpus"], CPUS);
        assert_eq!(
            got["next_start"],
            json!({ "cpus": RESTART_CPUS, "memory_mib": MEMORY_MIB, "disk_gib": DISK_GIB })
        );
        assert_eq!(got["revision"], 1);
    }

    #[test]
    fn a_restart_starts_with_the_new_size() {
        let rig = Rig::start();
        let computer = rig.sized(true);

        let reply = rig.resized(&computer, json!({ "cpus": RESTART_CPUS }), RESTART);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let resized = json_of(&reply);
        assert_eq!(resized["state"], RUNNING);
        assert_eq!(resized["cpus"], RESTART_CPUS);
        assert_eq!(resized["next_start"], Value::Null);
    }

    #[test]
    fn a_restart_that_fails_starts_again_with_the_old_size() {
        let rig = Rig::start();
        let computer = rig.sized(true);

        let reply = rig.resized(
            &computer,
            json!({ "memory_mib": UNBOOTABLE_MEMORY_MIB, "disk_gib": GROWN_DISK_GIB }),
            RESTART,
        );
        let got = json_of(&rig.as_secret(Method::GET, &of(COMPUTER_PATH, NAME), None));

        assert_eq!(
            reply.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            reply.body
        );
        let refused = json_of(&reply);
        assert_eq!(refused[REASON_FIELD], REASON_ROLLED_BACK);
        assert!(
            refused["error"]
                .as_str()
                .is_some_and(|error| error.contains(OUT_OF_MEMORY)),
            "{refused}"
        );
        assert_eq!(got["state"], RUNNING);
        assert_eq!(got["memory_mib"], MEMORY_MIB);
        assert_eq!(got["disk_gib"], GROWN_DISK_GIB);
        assert_eq!(got["next_start"], Value::Null);
        assert_eq!(got["revision"], 1);
    }

    #[test_case(json!({ "cpus": RESTART_CPUS }), NOW, None, REASON_NEEDS_RESTART; "a_change_that_needs_a_restart_now")]
    #[test_case(json!({ "cpus": LIVE_CPUS }), NOW, Some(STALE_REVISION), REASON_CHANGED; "a_change_from_an_old_revision")]
    fn a_resize_is_refused_as_a_conflict(
        change: Value,
        policy: &str,
        revision: Option<u64>,
        reason: &str,
    ) {
        let rig = Rig::start();
        let mut computer = rig.sized(true);
        if let Some(revision) = revision {
            computer["revision"] = json!(revision);
        }

        let refused = rig.resized(&computer, change, policy);
        let got = json_of(&rig.as_secret(Method::GET, &of(COMPUTER_PATH, NAME), None));

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], reason);
        assert_eq!(got["cpus"], CPUS);
        assert_eq!(got["revision"], 0);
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
    #[test_case(json!({ "name": NAME, "image": IMAGE, "cpus": ComputersConfig::default().max_cpus + 1 }); "too_many_cpus")]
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
    fn image_launch_uses_the_reviewed_preset_rules() {
        let rig = Rig::start();
        let list = || json_of(&rig.as_secret(Method::GET, firewall::PATH, None));
        let catalog = list();
        let web = catalog["presets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|preset| preset["id"] == "web")
            .unwrap();
        let create =
            |network| rig.create(json!({"name": NAME, "image": IMAGE, "network": network}));
        assert!(
            !create(json!({"version": 2, "mode": "restricted"}))
                .status
                .is_success()
        );
        let reply = create(web["policy"].clone());
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        rig.settled(NAME);
        let view = &list()["computers"][0];
        assert_eq!(view["status"], "live");
        assert_eq!(view["policy"], web["policy"]);
    }

    #[test]
    fn firewall_route_rejects_stale_and_unversioned_changes() {
        let rig = Rig::start();
        rig.created(NAME);
        let list = || json_of(&rig.as_secret(Method::GET, firewall::PATH, None));
        let catalog = list();
        let row = &catalog["computers"][0];
        let request = |body| rig.as_secret(Method::POST, firewall::PATH, Some(body));
        let mut block = json!({"action":"block","target":{"id":row["id"],"boot":row["boot"],"revision":row["revision"]}});
        assert_eq!(request(block.clone()).status, StatusCode::CONFLICT);
        block["protocol"] = catalog["protocol"].clone();
        let answer = request(block.clone());
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        let after = list();
        assert_eq!(after["computers"][0]["policy"]["mode"], "offline");
        assert_eq!(after["computers"][0]["status"], "live");
        assert_eq!(request(block).status, StatusCode::CONFLICT);
    }

    #[test]
    fn keeping_a_disposable_checks_the_reviewed_boot_and_removes_only_the_source() {
        let rig = Rig::start();
        let request = |body| rig.as_secret(Method::POST, launches::PATH, Some(body));
        let images = json_of(&rig.as_secret(Method::GET, IMAGES_PATH, None));
        let base = images
            .as_array()
            .unwrap()
            .iter()
            .find(|image| image["id"] == DESKTOP_BASE)
            .unwrap();
        let mut start = json!({
            "action":"start", "source":{"kind":"image","image":DESKTOP_BASE,"digest":base["local_digest"]},
            "size":{"cpus":CPUS, "memory_mib":MEMORY_MIB,"disk_gib":DISK_GIB},
            "home_gib":SMALLER_DISK_GIB, "minutes":1
        });
        assert_eq!(request(start.clone()).status, StatusCode::CONFLICT);
        start["protocol"] = launches::PROTOCOL.into();
        let mut bad = start.clone();
        bad["network"] = json!("public");
        assert_eq!(request(bad).status, StatusCode::UNPROCESSABLE_ENTITY);
        start["firewall"] = Value::Null;
        assert_eq!(
            request(start.clone()).status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        start["firewall"] = json!({"version":1,"mode":"restricted","rules":[]});
        let made = request(start);
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        let source = &json_of(&made)["computer"];
        assert_eq!(source["network"], "managed");
        let state = &source["lifecycle"];
        assert_eq!(state["kind"], "disposable");
        let catalog = json_of(&rig.as_secret(Method::GET, firewall::PATH, None));
        assert_eq!(catalog["computers"][0]["policy"]["mode"], "restricted");
        assert_eq!(catalog["computers"][0]["status"], "live");
        assert!(state["deadline_ms"].is_number());
        let boot = state["boot"].as_u64().unwrap();
        let keep = |boot, stop| {
            request(json!({
                "protocol":launches::PROTOCOL, "action":"clone", "source":source["id"],
                "boot":boot, "revision":state["revision"], "name":NAME, "stop":stop
            }))
        };
        assert_eq!(keep(boot + 1, true).status, StatusCode::CONFLICT);
        assert_eq!(keep(boot, false).status, StatusCode::CONFLICT);
        let kept = keep(boot, true);
        assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
        let copy = &json_of(&kept)["computer"];
        assert_ne!(copy["id"], source["id"]);
        assert_eq!(copy["lifecycle"]["kind"], "independent");
        assert!(copy["lifecycle"]["deadline_ms"].is_null());
        let rows = json_of(&rig.as_secret(Method::GET, COMPUTERS_PATH, None));
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["id"], copy["id"]);
    }

    /// Makes every computer's upgrade print [`UPGRADE_LINE`], then run until it is killed.
    fn hanging_upgrade(rig: &Rig) {
        let backend = rig.server.server.computers().fake_backend().unwrap();
        let hanging = CannedExec {
            stdout: UPGRADE_LINE.as_bytes().to_vec(),
            hangs: true,
            ..CannedExec::default()
        };
        backend.on_exec(update_command(UPDATE_DIRECT), hanging);
    }

    fn update_request(rig: &Rig, mut body: Value) -> Reply {
        body["protocol"] = updates::PROTOCOL.into();
        rig.as_secret(Method::POST, updates::PATH, Some(body))
    }

    /// Update job `job` once it ended, or as it stands after [`WAIT`].
    fn update_ended(rig: &Rig, job: &Value) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let status = json_of(&update_request(
                rig,
                json!({"action": "status", "job": job}),
            ));
            if status["finished"] == true || Instant::now() > deadline {
                return status;
            }
            thread::sleep(POLL);
        }
    }

    #[test]
    fn an_update_job_upgrades_each_computer_and_reports_until_it_ends() {
        let rig = Rig::start();
        rig.created(NAME);
        let unversioned = json!({"action": "plan"});
        assert_eq!(
            rig.as_secret(Method::POST, updates::PATH, Some(unversioned))
                .status,
            StatusCode::CONFLICT
        );
        let plan = json_of(&update_request(&rig, json!({"action": "plan"})));
        assert_eq!(plan["targets"][0]["name"], NAME);
        assert_eq!(plan["targets"][0]["running"], true);

        let backend = rig.server.server.computers().fake_backend().unwrap();
        let upgrade = CannedExec {
            stdout: UPGRADE_LINE.as_bytes().to_vec(),
            ..CannedExec::default()
        };
        backend.on_exec(update_command(UPDATE_DIRECT), upgrade);
        let started = update_request(&rig, json!({"action": "start"}));
        assert_eq!(started.status, StatusCode::OK, "{}", started.body);
        let job = &json_of(&started)["job"];
        let ended = update_ended(&rig, job);

        assert_eq!(ended["items"][0]["result"]["result"], "updated");
        assert_eq!(ended["items"][0]["target"]["name"], NAME);
        let listed = json_of(&update_request(&rig, json!({"action": "list"})));
        assert_eq!(listed["jobs"][0]["job"], *job);
        assert_eq!(ended["logs"], true);
        let log = |after: &Value| {
            let read =
                json!({"action": "log", "id": ended["items"][0]["target"]["id"], "after": after});
            json_of(&update_request(&rig, read))
        };
        let whole = log(&json!(0));
        assert_eq!(whole["text"], format!("{UPGRADE_LINE}\n"));
        assert_eq!(log(&whole["next"])["text"], "");
        assert_eq!(rig.settled(NAME)["state"], RUNNING);
        let unknown = json!({"action": "status", "job": job.as_u64().unwrap() + 1});
        assert_eq!(update_request(&rig, unknown).status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_running_update_refuses_another_until_it_is_cancelled() {
        let rig = Rig::start();
        rig.created(NAME);
        hanging_upgrade(&rig);
        let start = || update_request(&rig, json!({"action": "start"}));
        let started = start();
        assert_eq!(started.status, StatusCode::OK, "{}", started.body);
        let job = &json_of(&started)["job"];

        assert_eq!(start().status, StatusCode::CONFLICT);
        let cancelled = update_request(&rig, json!({"action": "cancel", "job": job}));
        assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.body);
        let ended = update_ended(&rig, job);

        assert_eq!(ended["items"][0]["result"]["result"], "cancelled");
        assert_eq!(start().status, StatusCode::OK);
    }

    #[test]
    fn restarting_after_an_update_checks_the_boot_it_names() {
        let rig = Rig::start();
        let computer = rig.created(NAME);
        let boot = computer["lifecycle"]["boot"].as_u64().unwrap();
        let restart = |boot| {
            let targets = json!([{"id": computer["id"], "boot": boot}]);
            json_of(&update_request(
                &rig,
                json!({"action": "restart", "targets": targets}),
            ))
        };

        assert!(restart(boot + 1)["results"][0]["error"].is_string());
        assert!(restart(boot)["results"][0]["error"].is_null());
        let restarted = rig.settled(NAME);
        assert_eq!(restarted["state"], RUNNING);
        assert!(restarted["lifecycle"]["boot"].as_u64().unwrap() > boot);
    }

    fn initial_home_draft(rig: &Rig, id: &str, boot: u64, revision: &Value) -> Value {
        let post = |body| rig.as_secret(Method::POST, INITIAL_HOME_PATH, Some(body));
        let list = json!({"protocol":templates::INITIAL_HOME_PROTOCOL,"template":id,"revision":revision,"boot":boot,"action":"list","area":"initial"});
        for field in ["protocol", "revision", "boot"] {
            let mut stale = list.clone();
            stale[field] = json!(stale[field].as_u64().unwrap() + 1);
            assert_eq!(post(stale).status, StatusCode::CONFLICT);
        }
        let mut unknown = list.clone();
        unknown["root"] = json!(GUEST_ROOT);
        assert_eq!(post(unknown).status, StatusCode::UNPROCESSABLE_ENTITY);
        let reply = post(list.clone());
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
        assert!(
            json_of(&reply)["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["path"] == ".bashrc")
        );
        list
    }

    fn initial_home_candidate(rig: &Rig, mut list: Value, system: &Value, revision: &Value) {
        let post = |body| rig.as_secret(Method::POST, INITIAL_HOME_PATH, Some(body));
        list["revision"] = revision.clone();
        list["system"] = system.clone();
        assert_eq!(post(list.clone()).status, StatusCode::BAD_REQUEST);
        list.as_object_mut().unwrap().remove("boot");
        let inspected = post(list.clone());
        assert_eq!(inspected.status, StatusCode::OK, "{}", inspected.body);
        let file = &json_of(&inspected)["entries"][0];
        list["area"] = json!("draft");
        assert_eq!(post(list.clone()).status, StatusCode::BAD_REQUEST);
        list.as_object_mut().unwrap().remove("area");
        list["action"] = json!("remove");
        list["path"] = file["path"].clone();
        list["token"] = file["token"].clone();
        assert_eq!(post(list.clone()).status, StatusCode::BAD_REQUEST);
        list["action"] = json!("read");
        list["area"] = json!("initial");
        assert!(json_of(&post(list))["content"].is_string());
    }

    #[test]
    fn template_requests_check_the_protocol_and_the_reviewed_boot() {
        let rig = Rig::start();
        let request = |body| rig.as_secret(Method::POST, templates::PATH, Some(body));
        let images = json_of(&rig.as_secret(Method::GET, IMAGES_PATH, None));
        let base = images
            .as_array()
            .unwrap()
            .iter()
            .find(|image| image["id"] == DESKTOP_BASE)
            .unwrap();
        let mut draft = json!({
            "action":"draft", "name":NAME, "image":DESKTOP_BASE, "digest":base["local_digest"],
            "size":{"cpus":CPUS, "memory_mib":MEMORY_MIB, "disk_gib":DISK_GIB}, "home_gib":SMALLER_DISK_GIB
        });
        assert_eq!(request(draft.clone()).status, StatusCode::CONFLICT);
        draft["protocol"] = TEMPLATE_PROTOCOL.into();
        draft["network"] = json!("public");
        assert_eq!(
            request(draft.clone()).status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        draft.as_object_mut().unwrap().remove("network");
        let mut stale = draft.clone();
        stale["digest"] = json!("stale");
        assert_eq!(request(stale).status, StatusCode::CONFLICT);
        let made = request(draft);
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        let draft = &json_of(&made)["computer"];
        let id = draft["id"].as_str().unwrap();
        let boot = draft["lifecycle"]["boot"].as_u64().unwrap();
        let listing = || json_of(&rig.as_secret(Method::GET, templates::PATH, None));
        let revision = || listing()["templates"][0]["revision"].clone();
        assert_eq!(listing()["initial_home"], templates::INITIAL_HOME_PROTOCOL);
        assert_eq!(listing()["transfer"], TRANSFER_PROTOCOL);
        let home = initial_home_draft(&rig, id, boot, &revision());
        let incomplete = json!({"protocol":TEMPLATE_PROTOCOL,"action":"pin","id":id,"revision":draft["lifecycle"]["revision"]});
        assert_eq!(request(incomplete).status, StatusCode::UNPROCESSABLE_ENTITY);
        let admin = |generation| {
            rig.as_secret(
                Method::POST,
                &of(TERMINALS_PATH, NAME),
                Some(json!({"admin":true,"id":id,"boot":generation})),
            )
        };
        assert_eq!(admin(boot + 1).status, StatusCode::CONFLICT);
        assert_eq!(admin(boot).status, StatusCode::CREATED);
        let stop = |generation| {
            rig.as_secret(
                Method::POST,
                &format!("{}?id={id}&boot={generation}", of(STOP_PATH, NAME)),
                None,
            )
        };
        assert_eq!(stop(boot + 1).status, StatusCode::CONFLICT);
        assert_eq!(stop(boot).status, StatusCode::OK);
        assert_eq!(
            rig.as_secret(Method::POST, INITIAL_HOME_PATH, Some(home.clone()))
                .status,
            StatusCode::CONFLICT
        );
        let seal = request(
            json!({"protocol":TEMPLATE_PROTOCOL,"action":"seal","template":id,"revision":revision()}),
        );
        assert_eq!(seal.status, StatusCode::OK, "{}", seal.body);
        let system = json_of(&seal)["system"].clone();
        initial_home_candidate(&rig, home, &system, &revision());
        assert_eq!(
            listing()["templates"][0]["systems"][0]["state"],
            "candidate"
        );
        let preview = request(
            json!({"protocol":TEMPLATE_PROTOCOL,"action":"preview","template":id,"revision":revision(),"system":system}),
        );
        assert_eq!(preview.status, StatusCode::OK, "{}", preview.body);
        assert_eq!(
            json_of(&preview)["computer"]["lifecycle"]["kind"],
            "disposable"
        );
        let listed = listing();
        let candidate = &listed["templates"][0]["systems"][0];
        assert_eq!(candidate["id"], system);
        assert_eq!(candidate["state"], "tested");
        assert!(candidate.get("artifact").is_none());
        let publish = request(
            json!({"protocol":TEMPLATE_PROTOCOL,"action":"publish","template":id,"revision":revision(),"system":system,"notes":""}),
        );
        assert_eq!(publish.status, StatusCode::OK, "{}", publish.body);
        assert_eq!(
            listing()["templates"][0]["current"],
            json_of(&publish)["version"]
        );
    }

    /// A request for each way to make a computer in `space`: its path and its body. What they
    /// start from is in General.
    fn makers(rig: &Rig, space: Option<SpaceId>) -> [(&'static str, Value); 7] {
        let hanging = CannedExec {
            hangs: true,
            ..CannedExec::default()
        };
        let backend = rig.server.server.computers().fake_backend().unwrap();
        backend.on_exec(Command::Argv(vec![PROGRAM.to_owned()]), hanging);
        let images = json_of(&rig.as_secret(Method::GET, IMAGES_PATH, None));
        let mut images = images.as_array().unwrap().iter();
        let base = images.find(|image| image["id"] == DESKTOP_BASE).unwrap();
        let digest = &base["local_digest"];
        let size = json!({ "cpus": CPUS, "memory_mib": MEMORY_MIB, "disk_gib": DISK_GIB });

        let of_template = |action: &str, mut body: Value| {
            body["protocol"] = TEMPLATE_PROTOCOL.into();
            body["action"] = action.into();
            (templates::PATH, body)
        };
        let launch = |action: &str, mut body: Value| {
            body["protocol"] = launches::PROTOCOL.into();
            body["action"] = action.into();
            (launches::PATH, body)
        };
        let answer = |(path, body): (&str, Value)| {
            let reply = rig.as_secret(Method::POST, path, Some(body));
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            json_of(&reply)
        };
        let draft = answer(of_template(
            "draft",
            json!({
                "name": NAME, "image": DESKTOP_BASE, "digest": digest,
                "size": size, "home_gib": SMALLER_DISK_GIB,
            }),
        ));
        answer((&of(STOP_PATH, NAME), Value::Null));
        let template = &draft["computer"]["id"];
        let on_draft = |action: &str, mut body: Value| {
            let listed = json_of(&rig.as_secret(Method::GET, templates::PATH, None));
            body["template"] = template.clone();
            body["revision"] = listed["templates"][0]["revision"].clone();
            of_template(action, body)
        };
        let published = &answer(on_draft("seal", json!({})))["system"];
        let preview = answer(on_draft("preview", json!({ "system": published })));
        let publish = on_draft("publish", json!({ "system": published, "notes": "" }));
        let version = &answer(publish)["version"];

        let source = &preview["computer"];
        let state = &source["lifecycle"];
        let disposable = json!({
            "source": { "kind": "image", "image": DESKTOP_BASE, "digest": digest },
            "size": size, "home_gib": SMALLER_DISK_GIB, "minutes": 1, "space": space,
        });
        let independent = json!({
            "name": "independent", "template": template, "version": version,
            "size": size, "home_gib": SMALLER_DISK_GIB, "space": space,
        });
        let mut linked = independent.clone();
        linked["name"] = "linked".into();
        linked["follow"] = false.into();
        [
            (
                COMPUTERS_PATH,
                json!({ "name": "created", "image": IMAGE, "space": space }),
            ),
            of_template("link", linked),
            launch("independent", independent),
            launch("start", disposable.clone()),
            launch(
                "run",
                json!({ "request": disposable, "command": [PROGRAM] }),
            ),
            launch(
                "clone",
                json!({
                    "source": source["id"], "boot": state["boot"], "revision": state["revision"],
                    "name": "copy", "stop": true, "space": space,
                }),
            ),
            (
                nodes::PATH,
                json!({
                    "protocol": nodes::PROTOCOL, "action": "launch", "request": disposable,
                    "archive_sha256": FAKE_NODE_DIGEST,
                }),
            ),
        ]
    }

    #[test_case(true; "the_space_it_names")]
    #[test_case(false; "general_when_it_names_none")]
    fn a_new_computer_belongs_to(named: bool) {
        let rig = Rig::roomy();
        let device = rig.server.device_token();
        let space = named.then(|| rig.space());

        for (path, body) in makers(&rig, space) {
            let made = rig.send(Method::POST, path, &device, Some(body.clone()));

            assert!(made.status.is_success(), "{body}: {}", made.body);
            let made = json_of(&made);
            let computer = made.get("computer").unwrap_or(&made);
            assert_eq!(rig.home(computer), space.unwrap_or(GENERAL), "{body}");
        }
    }

    #[test_case(SpaceId::generate(); "nobody_knows")]
    #[test_case(ALL_SPACES; "that_only_holds_limits")]
    fn no_computer_is_made_in_a_space(space: SpaceId) {
        let rig = Rig::roomy();
        let device = rig.server.device_token();
        let makers = makers(&rig, Some(space));
        let count = || {
            let listed = json_of(&rig.as_secret(Method::GET, COMPUTERS_PATH, None));
            listed.as_array().unwrap().len()
        };
        let before = count();

        for (path, body) in makers {
            let refused = rig.send(Method::POST, path, &device, Some(body.clone()));

            assert_eq!(refused.status, StatusCode::NOT_FOUND, "{body}");
            assert_eq!(json_of(&refused)[REASON_FIELD], UNKNOWN_SPACE_KIND);
        }
        assert_eq!(count(), before);
    }

    #[test]
    fn the_image_catalog_tells_whether_each_image_is_here() {
        let rig = Rig::start();

        let images = rig.as_secret(Method::GET, IMAGES_PATH, None);

        assert_eq!(images.status, StatusCode::OK, "{}", images.body);
        let images = json_of(&images);
        let desktops: Vec<&Value> = images
            .as_array()
            .unwrap()
            .iter()
            .filter(|image| image["desktop"] == true)
            .collect();
        assert!(!desktops.is_empty(), "{images}");
        assert!(
            desktops.iter().all(|image| image["availability"] == LOCAL),
            "{images}"
        );
    }

    #[test]
    fn an_archive_names_the_catalog_image_it_holds() {
        let rig = Rig::start();
        let directory = tempfile::tempdir().unwrap();
        let archive = rig.archive(&directory);

        let inspected = rig.as_secret(
            Method::POST,
            INSPECT_PATH,
            Some(json!({ "archive": archive })),
        );

        assert_eq!(inspected.status, StatusCode::OK, "{}", inspected.body);
        assert_eq!(
            json_of(&inspected),
            json!({
                "size_bytes": fs::metadata(&archive).unwrap().len(),
                "references": [ARCHIVED_IMAGE],
                "title": ARCHIVED_TITLE,
                "image_id": CATALOG_ID,
            })
        );
    }

    #[test]
    fn a_create_can_restrict_administrator_access() {
        let rig = Rig::start();
        rig.server
            .server
            .computers()
            .fake_backend()
            .unwrap()
            .add_image(
                IMAGE,
                ImageInfo {
                    labels: BTreeMap::from([(USER_LABEL.to_owned(), IMAGE_USER.to_owned())]),
                    ..ImageInfo::default()
                },
            );

        let accepted = rig.create(json!({ "name": NAME, "image": IMAGE, "admin": "restricted" }));
        let created = rig.settled(NAME);

        assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
        assert_eq!(created["state"], RUNNING, "{created}");
        assert_eq!(created["admin"], "restricted");
    }

    #[test]
    fn a_create_from_an_archive_makes_its_catalog_image_local() {
        let rig = Rig::start();
        let directory = tempfile::tempdir().unwrap();
        let archive = rig.archive(&directory);

        let accepted = rig.create(json!({ "name": NAME, "image": CATALOG_ID, "archive": archive }));
        let created = rig.settled(NAME);
        let images = json_of(&rig.as_secret(Method::GET, IMAGES_PATH, None));

        assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
        assert_eq!(json_of(&accepted)["progress"]["archive"], ARCHIVE);
        assert_eq!(created["state"], RUNNING, "{created}");
        let image = images
            .as_array()
            .unwrap()
            .iter()
            .find(|image| image["id"] == CATALOG_ID)
            .unwrap();
        assert_eq!(image["availability"], LOCAL);
    }

    #[test_case(ARCHIVE; "a_relative_path")]
    #[test_case("/nonexistent/image.tar"; "a_missing_file")]
    #[test_case("/"; "a_directory")]
    #[test_case(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"); "a_file_that_is_no_archive")]
    fn an_archive_is_refused_for(archive: &str) {
        let rig = Rig::start();

        let inspected = rig.as_secret(
            Method::POST,
            INSPECT_PATH,
            Some(json!({ "archive": archive })),
        );
        let created = rig.create(json!({ "name": NAME, "image": CATALOG_ID, "archive": archive }));

        for refused in [inspected, created] {
            assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
            assert_eq!(json_of(&refused)[REASON_FIELD], REASON_INVALID);
        }
        assert_eq!(rig.settled(NAME), Value::Null);
    }

    #[test]
    fn a_create_that_fails_once_listed_is_kept_until_dismissed_or_tried_again() {
        let rig = Rig::start();
        rig.server
            .server
            .computers()
            .fake_backend()
            .unwrap()
            .fail_next_create();

        let space = rig.space();
        let accepted = rig.create(json!({ "name": NAME, "image": IMAGE, "space": space }));
        let gone = rig.settled(NAME);
        let failed = json_of(&rig.as_secret(Method::GET, RUNTIME_PATH, None))["failed"].take();
        let retried = rig.as_secret(Method::POST, &of(RETRY_PATH, NAME), None);
        let created = rig.settled(NAME);
        let home = rig.home(&created);
        rig.server
            .server
            .computers()
            .fake_backend()
            .unwrap()
            .fail_next_create();
        rig.as_secret(
            Method::DELETE,
            &format!("{}?stop=true", of(COMPUTER_PATH, NAME)),
            None,
        );
        rig.create(json!({ "name": NAME, "image": IMAGE }));
        rig.settled(NAME);
        let again = json_of(&rig.as_secret(Method::GET, RUNTIME_PATH, None))["failed"].take();
        let dismiss = FAILED_PATH.replace(ID_PLACEHOLDER, again[0]["id"].as_str().unwrap());
        let dismissed = rig.as_secret(Method::DELETE, &dismiss, None);
        let after = json_of(&rig.as_secret(Method::GET, RUNTIME_PATH, None))["failed"].take();

        assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
        assert_eq!(gone, Value::Null);
        assert_eq!(failed[0]["name"], NAME, "{failed}");
        assert_eq!(failed[0]["image"], IMAGE, "{failed}");
        assert_eq!(failed[0]["downloaded"], false, "{failed}");
        assert_eq!(failed[0]["space"], json!(space), "{failed}");
        assert_eq!(again[0].get("space"), None, "{again}");
        assert!(
            failed[0]["error"].as_str().unwrap().contains(FAILED_CREATE),
            "{failed}"
        );
        assert_eq!(retried.status, StatusCode::ACCEPTED, "{}", retried.body);
        assert_eq!(created["state"], RUNNING, "{created}");
        assert_eq!(home, space);
        assert_eq!(
            dismissed.status,
            StatusCode::NO_CONTENT,
            "{}",
            dismissed.body
        );
        assert_eq!(after, json!([]));
    }

    #[test]
    fn dismissing_a_failure_twice_leaves_a_computer_of_its_name() {
        let rig = Rig::start();
        rig.server
            .server
            .computers()
            .fake_backend()
            .unwrap()
            .fail_next_create();
        rig.create(json!({ "name": NAME, "image": IMAGE }));
        rig.settled(NAME);
        let failed = json_of(&rig.as_secret(Method::GET, RUNTIME_PATH, None))["failed"].take();
        let dismiss = FAILED_PATH.replace(ID_PLACEHOLDER, failed[0]["id"].as_str().unwrap());
        let service = rig.server.server.computers();
        rig.server.block_on(async {
            let request = CreateRequest {
                name: NAME.to_owned(),
                image: IMAGE.to_owned(),
                created_by: USER_CREATOR.to_owned(),
                ..CreateRequest::default()
            };
            created(service, request).await.unwrap()
        });

        let first = rig.as_secret(Method::DELETE, &dismiss, None);
        let second = rig.as_secret(Method::DELETE, &dismiss, None);

        assert_eq!(first.status, StatusCode::NO_CONTENT, "{}", first.body);
        assert_eq!(second.status, StatusCode::NOT_FOUND, "{}", second.body);
        assert_eq!(rig.settled(NAME)["state"], RUNNING);
    }

    #[test]
    fn a_create_under_way_is_cancelled_and_forgotten() {
        let rig = Rig::start();
        let backend = rig.server.server.computers().fake_backend().unwrap();
        let release = backend.hold_next_create(Progress::of(Phase::Downloading));

        let accepted = rig.create(json!({ "name": NAME, "image": IMAGE }));
        let refused = rig.as_secret(Method::DELETE, &of(COMPUTER_PATH, NAME), None);
        let cancelled = rig.as_secret(Method::POST, &of(CANCEL_PATH, NAME), None);
        let gone = rig.settled(NAME);
        let again = rig.as_secret(Method::POST, &of(CANCEL_PATH, NAME), None);
        let failed = json_of(&rig.as_secret(Method::GET, RUNTIME_PATH, None))["failed"].take();
        release.notify_one();

        assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
        assert_eq!(json_of(&accepted)["progress"]["phase"], "preparing");
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], REASON_CREATING);
        assert_eq!(
            cancelled.status,
            StatusCode::NO_CONTENT,
            "{}",
            cancelled.body
        );
        assert_eq!(gone, Value::Null);
        assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
        assert_eq!(failed, json!([]));
    }

    #[test_case(RegistryError::Unavailable(CATALOG_ID.to_owned()); "an_unpublished_image")]
    #[test_case(RegistryError::Backend(BackendError::ImageRefused { reference: IMAGE.to_owned(), detail: String::new() }); "an_image_the_registry_refused")]
    fn an_image_no_create_can_use_is_unavailable(error: RegistryError) {
        assert_eq!(
            ComputerRefusal::Registry(error).status_and_reason(),
            (StatusCode::NOT_FOUND, REASON_IMAGE_UNAVAILABLE)
        );
    }

    #[test]
    fn a_device_can_disable_only_the_registration_it_reviewed() {
        const DIGEST: [u8; 32] = [9; 32];
        let rig = Rig::start();
        let vm = rig.sized(false);
        let id = serde_json::from_value(vm["id"].clone()).unwrap();
        let links = rig.server.server.links().unwrap();
        let mut store = ComputerStore::open(&rig.server.state_dir).unwrap();
        let reviewed = store.lifecycle(id).unwrap().unwrap();
        nodes::register(&mut store, links, &reviewed, DIGEST).unwrap();
        let node = store.node_enrollment(id).unwrap().unwrap();
        let device = rig.server.device_token();
        let disable = |enrollment| {
            rig.send(Method::POST, nodes::PATH, &device, Some(json!({
            "protocol": nodes::PROTOCOL, "action":"disable", "id":id, "enrollment":enrollment
        })))
        };
        assert_eq!(disable(node.revision + 1).status, StatusCode::CONFLICT);
        assert!(links.local_computer_reserved(&node).unwrap());
        assert_eq!(disable(node.revision).status, StatusCode::OK);
        assert!(!links.local_computer_reserved(&node).unwrap());
        assert_eq!(store.node_enrollment(id).unwrap(), None);
        assert!(links.reserve_local_computer(&node, reviewed.boot).is_err());
        assert_eq!(rig.settled(NAME)["state"], STOPPED);
    }

    #[test]
    fn only_a_device_downloads_the_build_computers_need() {
        let rig = Rig::start();
        let device = rig.server.device_token();
        let builds = |download: bool| {
            Some(json!({
                "protocol": nodes::PROTOCOL, "action": "builds", "download": download,
            }))
        };
        let view = |download| {
            let reply = rig.send(Method::POST, nodes::PATH, &device, builds(download));
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            json_of(&reply)["view"].clone()
        };

        let refused = rig.as_secret(Method::POST, nodes::PATH, builds(true));
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
        let before = view(false);
        assert_eq!(before["archives"], json!([]));
        assert_eq!(before["download"]["state"], "idle");
        assert_eq!(view(true)["download"]["state"], "downloading");
        let deadline = Instant::now() + WAIT;
        while view(false)["archives"] == json!([]) && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        assert_eq!(view(false)["archives"], json!([FAKE_NODE_DIGEST]));
    }

    #[test]
    fn an_update_job_also_updates_the_node_of_an_enrolled_computer() {
        const DIGEST: [u8; 32] = [9; 32];
        let rig = Rig::start();
        let backend = rig.server.server.computers().fake_backend().unwrap();
        backend.set_node_builds(vec![FAKE_NODE_DIGEST]);
        backend.add_image(
            IMAGE,
            ImageInfo {
                labels: BTreeMap::from([(USER_LABEL.to_owned(), IMAGE_USER.to_owned())]),
                ..ImageInfo::default()
            },
        );
        let vm = rig.sized(false);
        let id = serde_json::from_value(vm["id"].clone()).unwrap();
        let mut store = ComputerStore::open(&rig.server.state_dir).unwrap();
        let reviewed = store.lifecycle(id).unwrap().unwrap();
        let links = rig.server.server.links().unwrap();
        nodes::register(&mut store, links, &reviewed, DIGEST).unwrap();
        let device = rig.server.device_token();
        let chosen = || {
            let status = json!({"protocol": nodes::PROTOCOL, "action": "status", "id": id});
            json_of(&rig.send(Method::POST, nodes::PATH, &device, Some(status)))["archive_sha256"]
                .clone()
        };
        assert_eq!(chosen(), json!(DIGEST));

        let started = json_of(&update_request(&rig, json!({"action": "start"})));
        assert_eq!(started["nodes"][0]["target"]["build"], "ready");
        let ended = update_ended(&rig, &started["job"]);

        assert_eq!(ended["finished"], true, "{ended}");
        assert_eq!(ended["nodes"][0]["result"]["result"], "staged", "{ended}");
        assert_eq!(chosen(), json!(FAKE_NODE_DIGEST));
    }

    #[test]
    fn only_a_device_reviews_what_a_computer_may_spend() {
        const DIGEST: [u8; 32] = [9; 32];
        const DAILY: u64 = 1_000;
        let rig = Rig::start();
        let vm = rig.sized(false);
        let id = serde_json::from_value(vm["id"].clone()).unwrap();
        let links = rig.server.server.links().unwrap();
        let mut store = ComputerStore::open(&rig.server.state_dir).unwrap();
        let reviewed = store.lifecycle(id).unwrap().unwrap();
        nodes::register(&mut store, links, &reviewed, DIGEST).unwrap();
        let node = store.node_enrollment(id).unwrap().unwrap();
        let ask = |request| {
            Some(json!({ "protocol": nodes::PROTOCOL, "action": "funding", "request": request }))
        };
        let set = |model: &str, attempts: u32| {
            let quota = json!({
                "maximum": { "tokens": DAILY, "cost_micros": DAILY },
                "attempts": attempts, "concurrent": 1,
            });
            ask(json!({
                "action": "set",
                "review": {
                    "binding": {
                        "hub": node.hub, "host": node.host, "computer": id,
                        "revision": node.revision, "boot": reviewed.boot, "expires_at": null,
                    },
                    "guest": NodeId::generate(), "revision": 0,
                },
                "access": {
                    "initiation": "guest", "retention": "hub",
                    "models": [{ "model": model, "account": "work", "output_cap": 1 }],
                    "daily": quota, "parent": quota,
                },
            }))
        };
        let inspect = ask(json!({
            "action": "inspect", "host": node.host, "id": id, "enrollment": node.revision,
        }));
        let device = rig.server.device_token();
        let send = |body| rig.send(Method::POST, nodes::PATH, &device, body);

        let secret = rig.as_secret(Method::POST, nodes::PATH, inspect.clone());
        assert_eq!(secret.status, StatusCode::FORBIDDEN, "{}", secret.body);
        assert_eq!(json_of(&secret)[REASON_FIELD], REASON_DEVICE_ONLY);
        let unpaired = send(inspect);
        assert_eq!(unpaired.status, StatusCode::CONFLICT, "{}", unpaired.body);
        for body in [set("missing/model", 0), set("missing/model", 1)] {
            let refused = send(body);
            assert_eq!(
                refused.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                refused.body
            );
        }
    }

    #[test_case(IMAGE_USER, nodes::BUILD_MISSING; "missing_archive")]
    #[test_case("root", UNSUPPORTED_ACCOUNT; "privileged_image")]
    fn node_registration_checks_the_device_build_and_reviewed_computer_without_booting_it(
        user: &str,
        expected: &str,
    ) {
        let rig = Rig::start();
        rig.server
            .server
            .computers()
            .fake_backend()
            .unwrap()
            .add_image(
                IMAGE,
                ImageInfo {
                    labels: BTreeMap::from([(USER_LABEL.to_owned(), user.to_owned())]),
                    ..ImageInfo::default()
                },
            );
        let vm = rig.sized(false);
        let device = rig.server.device_token();
        let status = json!({"protocol":nodes::PROTOCOL, "action":"status", "id":vm["id"]});
        let send = |body| rig.send(Method::POST, nodes::PATH, &device, Some(body));
        let mut enable = json!({
            "protocol": nodes::PROTOCOL, "action":"enable", "name":NAME, "id":vm["id"],
            "revision": vm["lifecycle"]["revision"], "boot":vm["lifecycle"]["boot"],
            "archive_sha256": vec![0; 32]
        });
        assert_eq!(
            rig.as_secret(Method::POST, nodes::PATH, Some(enable.clone()))
                .status,
            StatusCode::FORBIDDEN
        );
        let refused = send(enable.clone());
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert_eq!(json_of(&refused)["error"], expected);
        enable["revision"] = STALE_REVISION.into();
        assert_eq!(json_of(&send(enable.clone()))[REASON_FIELD], REASON_CHANGED);
        enable["model_access"] = true.into();
        assert_eq!(send(enable).status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(json_of(&send(status))["state"], "disabled");
        let after = rig.settled(NAME);
        assert_eq!(after["state"], STOPPED);
        assert_eq!(after["lifecycle"], vm["lifecycle"]);
    }

    #[test]
    fn a_disposable_with_caudra_starts_only_for_a_device_and_only_with_the_build() {
        let rig = Rig::start();
        let launch = json!({
            "protocol": nodes::PROTOCOL, "action": "launch", "archive_sha256": vec![0; 32],
            "request": {
                "source": {"kind": "image", "image": CATALOG_ID, "digest": ""},
                "size": {"cpus": 1, "memory_mib": 512, "disk_gib": 8}, "home_gib": 1, "minutes": 5
            }
        });
        let secret = rig.as_secret(Method::POST, nodes::PATH, Some(launch.clone()));
        assert_eq!(secret.status, StatusCode::FORBIDDEN);
        let device = rig.server.device_token();
        let refused = rig.send(Method::POST, nodes::PATH, &device, Some(launch));
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(json_of(&refused)["error"], nodes::BUILD_MISSING);
        let listed = rig.send(Method::GET, COMPUTERS_PATH, &device, None);
        assert_eq!(json_of(&listed), json!([]));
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
            json!({ "installed": true, "default_network": ComputersConfig::default().network, "install": { "state": "idle" }, "failed": [] })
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
