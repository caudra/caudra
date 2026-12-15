//! A node's computers over its API: list, create, start, stop and remove them, read their
//! logs, the image catalog, the guest kernel and its consent download, and terminals inside
//! them, which the terminal routes then serve as any other. Each refusal answers
//! `{error, reason}`.

mod service;

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_computer::backend::BackendError;
use caudra_computer::catalog::{Catalog, CatalogError, CatalogImage};
use caudra_computer::microsandbox::OpenError;
use caudra_computer::registry::{Computer, CreateRequest, RegistryError, USER_CREATOR};
use caudra_computer::runtime::home::HomeError;
use caudra_computer::runtime::kernel::KernelError;
use caudra_config::computers::ComputerNetwork;
use caudra_storage::computers::ComputerStoreError;
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::JoinError;

use crate::auth::Principal;
use crate::node::NodeState;
use crate::terminal::{TerminalInfo, TerminalRefusal};

pub(crate) use service::ComputerService;
use service::RuntimeStatus;

pub(crate) const COMPUTERS_PATH: &str = "/computers";
const COMPUTER_PATH: &str = "/computers/{name}";
const START_PATH: &str = "/computers/{name}/start";
const STOP_PATH: &str = "/computers/{name}/stop";
const LOGS_PATH: &str = "/computers/{name}/logs";
const TERMINALS_PATH: &str = "/computers/{name}/terminals";
/// This and [`RUNTIME_PATH`] sit where a computer's name would, which
/// [`caudra_computer::name::RESERVED_NAMES`] keeps from naming one.
const IMAGES_PATH: &str = "/computers/images";
const RUNTIME_PATH: &str = "/computers/runtime";
const INSTALL_PATH: &str = "/computers/runtime/install";
const MISSING_STATE: &str = "missing";
const DEFAULT_LOG_TAIL: usize = 200;
const MAX_LOG_TAIL: usize = 2000;
/// Where a terminal starts in a computer whose image names no user.
const GUEST_ROOT: &str = "/";

#[derive(Debug, Error)]
pub(crate) enum ComputerRefusal {
    #[error("this server runs no computers")]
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
    #[error(transparent)]
    Terminal(#[from] TerminalRefusal),
    #[error("a computer task stopped: {0}")]
    Task(#[from] JoinError),
}

#[derive(Serialize)]
struct ErrorReply {
    error: String,
    reason: &'static str,
}

impl ComputerRefusal {
    fn status_and_reason(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Unavailable => (StatusCode::NOT_FOUND, "unavailable"),
            Self::RuntimeMissing => (StatusCode::CONFLICT, "runtime_missing"),
            Self::ConsentRequired => (StatusCode::BAD_REQUEST, "consent_required"),
            Self::DeviceOnly => (StatusCode::FORBIDDEN, "device_only"),
            Self::Installing => (StatusCode::CONFLICT, "installing"),
            Self::Kernel(KernelError::UnsupportedArch(_)) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "unsupported")
            }
            Self::Registry(error) => registry_status(error),
            Self::Store(ComputerStoreError::Unknown(_)) => (StatusCode::NOT_FOUND, "not_found"),
            Self::Open(_)
            | Self::Home(_)
            | Self::Kernel(_)
            | Self::Store(_)
            | Self::Catalog(_)
            | Self::Terminal(_)
            | Self::Task(_) => (StatusCode::INTERNAL_SERVER_ERROR, "failed"),
        }
    }
}

fn registry_status(error: &RegistryError) -> (StatusCode, &'static str) {
    match error {
        RegistryError::Name(_) => (StatusCode::BAD_REQUEST, "invalid_name"),
        RegistryError::Invalid(_) | RegistryError::Backend(BackendError::Invalid(_)) => {
            (StatusCode::BAD_REQUEST, "invalid")
        }
        RegistryError::Store(ComputerStoreError::Unknown(_))
        | RegistryError::Backend(BackendError::NotFound(_)) => (StatusCode::NOT_FOUND, "not_found"),
        RegistryError::Store(ComputerStoreError::NameTaken(_))
        | RegistryError::Backend(BackendError::AlreadyExists(_)) => {
            (StatusCode::CONFLICT, "name_taken")
        }
        RegistryError::Running(_) | RegistryError::Backend(BackendError::StillRunning(_)) => {
            (StatusCode::CONFLICT, "running")
        }
        RegistryError::Backend(BackendError::NotRunning(_)) => {
            (StatusCode::CONFLICT, "not_running")
        }
        RegistryError::Missing(_) => (StatusCode::CONFLICT, "missing"),
        RegistryError::TooManyRunning { .. } => (StatusCode::CONFLICT, "too_many_running"),
        RegistryError::Backend(BackendError::ImageNotFound(_)) => {
            (StatusCode::NOT_FOUND, "image_not_found")
        }
        RegistryError::Backend(BackendError::TimedOut(_)) => {
            (StatusCode::GATEWAY_TIMEOUT, "timed_out")
        }
        RegistryError::Store(ComputerStoreError::Session(_))
        | RegistryError::Backend(BackendError::SpawnFailed(_) | BackendError::Runtime(_))
        | RegistryError::Catalog(_)
        | RegistryError::Settings { .. }
        | RegistryError::Task(_) => (StatusCode::INTERNAL_SERVER_ERROR, "failed"),
    }
}

impl IntoResponse for ComputerRefusal {
    fn into_response(self) -> Response {
        if let Self::Terminal(refusal) = self {
            return refusal.into_response();
        }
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
    tail: Option<usize>,
}

#[derive(Serialize)]
struct Logs {
    output: String,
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
}

fn service(state: &NodeState) -> Result<&Arc<ComputerService>, ComputerRefusal> {
    state.computers.as_ref().ok_or(ComputerRefusal::Unavailable)
}

async fn list(State(state): State<Arc<NodeState>>) -> Result<Response, ComputerRefusal> {
    let listed = service(&state)?.list().await?;
    let views: Vec<ComputerView> = listed.iter().map(ComputerView::from).collect();
    Ok(Json(views).into_response())
}

/// Creates and boots a computer for the person using the page.
async fn create(
    State(state): State<Arc<NodeState>>,
    Json(body): Json<CreateBody>,
) -> Result<(StatusCode, Response), ComputerRefusal> {
    let service = service(&state)?;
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
    let created = service.computers().await?.create(request).await?;
    service.changed().await;
    Ok((
        StatusCode::CREATED,
        Json(ComputerView::from(&created)).into_response(),
    ))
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
    let service = service(&state)?;
    let computers = service.computers().await?;
    computers.start(&name).await?;
    service.changed().await;
    let computer = computers.get(&name).await?;
    Ok(Json(ComputerView::from(&computer)).into_response())
}

async fn stop(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<Response, ComputerRefusal> {
    let service = service(&state)?;
    let computers = service.computers().await?;
    computers.stop(&name).await?;
    service.changed().await;
    let computer = computers.get(&name).await?;
    Ok(Json(ComputerView::from(&computer)).into_response())
}

/// Removes a computer and its disk.
async fn remove(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    Query(query): Query<RemoveQuery>,
) -> Result<StatusCode, ComputerRefusal> {
    let service = service(&state)?;
    service.computers().await?.remove(&name, query.stop).await?;
    service.changed().await;
    Ok(StatusCode::NO_CONTENT)
}

/// The last `tail` chunks of output the computer's commands wrote, at most [`MAX_LOG_TAIL`].
async fn logs(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<Logs>, ComputerRefusal> {
    let computers = service(&state)?.computers().await?;
    computers.get(&name).await?;
    let tail = query.tail.unwrap_or(DEFAULT_LOG_TAIL).min(MAX_LOG_TAIL);
    let chunks = computers
        .backend()
        .logs(&name, tail)
        .await
        .map_err(RegistryError::from)?;
    let output = chunks
        .iter()
        .map(|chunk| String::from_utf8_lossy(chunk))
        .collect();
    Ok(Json(Logs { output }))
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

/// Starts the kernel download the user agreed to in the web UI. The secret is refused: the
/// agent holds it whenever it runs in a terminal.
async fn install(
    State(state): State<Arc<NodeState>>,
    Extension(holder): Extension<Principal>,
    Json(body): Json<InstallBody>,
) -> Result<(StatusCode, Json<RuntimeStatus>), ComputerRefusal> {
    if holder == Principal::Cli {
        return Err(ComputerRefusal::DeviceOnly);
    }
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

/// Opens a terminal on a login shell in a running computer, as the image's user in their home
/// when the image names one. The terminal routes serve it from then on.
async fn open_terminal(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<TerminalInfo>), ComputerRefusal> {
    let computers = service(&state)?.computers().await?;
    let computer = computers.get(&name).await?;
    let cwd = computer
        .settings
        .home()
        .unwrap_or_else(|| GUEST_ROOT.to_owned());
    let info = state
        .terminals
        .start_in_computer(&name, cwd.into(), |spec| async {
            Ok::<_, ComputerRefusal>(computers.start_pty(&name, spec).await?)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(info)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use http::Method;
    use http::header::{ORIGIN, SEC_WEBSOCKET_PROTOCOL};
    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::net::TcpStream;
    use tokio::time;
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
    use crate::terminal::{
        OUTPUT_TAG, TERMINAL_CONNECT_PATH, TERMINAL_PATH, TERMINAL_PROTOCOL, TERMINAL_TICKET_PATH,
        TERMINALS_PATH as OWN_TERMINALS_PATH,
    };
    use crate::test_server::{RAW_MODE, Reply, TestServer, self_path, terminal_hello};

    const NAME: &str = "dev";
    const OTHER_NAME: &str = "other";
    const IMAGE: &str = "docker.io/library/debian:stable";
    const RUNNING: &str = "running";
    const STOPPED: &str = "stopped";
    const REASON_FIELD: &str = "reason";
    const NAME_TAKEN: &str = "name_taken";
    const NOT_FOUND: &str = "not_found";
    const INVALID_NAME: &str = "invalid_name";
    const RUNNING_REASON: &str = "running";
    const NOT_RUNNING: &str = "not_running";
    const CONSENT_REQUIRED: &str = "consent_required";
    const DEVICE_ONLY: &str = "device_only";
    const NAME_PLACEHOLDER: &str = "{name}";
    const ID_PLACEHOLDER: &str = "{id}";
    const PAGE_ID: &str = "page-1";
    const FIRST_INPUT: u64 = 1;
    const TYPED: &str = "typed into a computer";
    const COLS: u16 = 100;
    const ROWS: u16 = 30;
    /// Long enough for the echo, so a terminal that never answers fails the test.
    const WAIT: Duration = Duration::from_secs(30);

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

        fn create(&self, name: &str) -> Reply {
            self.as_secret(
                Method::POST,
                COMPUTERS_PATH,
                Some(json!({ "name": name, "image": IMAGE })),
            )
        }

        fn created(&self, name: &str) -> Value {
            let reply = self.create(name);
            assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
            json_of(&reply)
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
        assert_eq!(json_of(&refused)[REASON_FIELD], RUNNING_REASON);
        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
        assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
        assert_eq!(json_of(&gone)[REASON_FIELD], NOT_FOUND);
    }

    #[test_case(NAME, StatusCode::CONFLICT, NAME_TAKEN; "a_name_taken")]
    #[test_case("Not A Name", StatusCode::BAD_REQUEST, INVALID_NAME; "an_invalid_name")]
    #[test_case("images", StatusCode::BAD_REQUEST, INVALID_NAME; "the_images_route")]
    #[test_case("runtime", StatusCode::BAD_REQUEST, INVALID_NAME; "the_runtime_route")]
    fn creating_is_refused_for(name: &str, status: StatusCode, reason: &str) {
        let rig = Rig::start();
        rig.created(NAME);

        let refused = rig.create(name);

        assert_eq!(refused.status, status, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], reason);
    }

    #[test]
    fn a_missing_computer_has_no_logs() {
        let rig = Rig::start();
        rig.created(NAME);

        let logs = rig.as_secret(Method::GET, &of(LOGS_PATH, NAME), None);
        let missing = rig.as_secret(Method::GET, &of(LOGS_PATH, OTHER_NAME), None);

        assert_eq!(logs.status, StatusCode::OK, "{}", logs.body);
        assert_eq!(json_of(&logs), json!({ "output": "" }));
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
        assert_eq!(json_of(&missing)[REASON_FIELD], NOT_FOUND);
    }

    #[test]
    fn the_image_catalog_is_listed() {
        let rig = Rig::start();

        let images = rig.as_secret(Method::GET, IMAGES_PATH, None);

        assert_eq!(images.status, StatusCode::OK, "{}", images.body);
        assert!(!json_of(&images).as_array().unwrap().is_empty());
    }

    #[test]
    fn a_missing_kernel_offers_its_download() {
        let rig = Rig::start();

        let runtime = rig.as_secret(Method::GET, RUNTIME_PATH, None);

        assert_eq!(runtime.status, StatusCode::OK, "{}", runtime.body);
        let runtime = json_of(&runtime);
        assert_eq!(runtime["installed"], false);
        assert!(runtime["download"].is_string(), "{runtime}");
        assert_eq!(runtime["install"], json!({ "state": "idle" }));
    }

    #[test_case(false, false, StatusCode::FORBIDDEN, DEVICE_ONLY; "the_secret")]
    #[test_case(true, false, StatusCode::BAD_REQUEST, CONSENT_REQUIRED; "a_device_without_consent")]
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

    #[test]
    fn a_terminal_in_a_computer_echoes_what_is_typed_and_closes() {
        let rig = Rig::start();
        rig.created(NAME);

        let opened = rig.as_secret(Method::POST, &of(TERMINALS_PATH, NAME), None);
        assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
        let info = json_of(&opened);
        assert_eq!(info["computer"], NAME);
        assert_eq!(info["cwd"], GUEST_ROOT);
        let id = &info["id"];
        let listed = json_of(&rig.as_secret(Method::GET, OWN_TERMINALS_PATH, None));
        assert_eq!(listed, json!([info]));

        let ticket = rig.as_secret(Method::POST, &of_terminal(TERMINAL_TICKET_PATH, id), None);
        assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
        let ticket = json_of(&ticket)["ticket"].as_str().unwrap().to_owned();
        let addr = rig.server.server.url().addr();
        let path = self_path(&of_terminal(TERMINAL_CONNECT_PATH, id));
        let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
        let protocols = format!("{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}");
        let headers = request.headers_mut();
        headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
        headers.insert(ORIGIN, rig.server.origin().parse().unwrap());
        let echoed = rig.server.block_on(async {
            let stream = TcpStream::connect(addr).await.unwrap();
            let mut socket = client_async(request, stream).await.unwrap().0;
            let hello = terminal_hello(PAGE_ID, FIRST_INPUT, 0, RAW_MODE);
            socket.send(Message::binary(hello)).await.unwrap();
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
    }

    #[test]
    fn a_stopped_computer_opens_no_terminal() {
        let rig = Rig::start();
        rig.created(NAME);
        rig.as_secret(Method::POST, &of(STOP_PATH, NAME), None);

        let refused = rig.as_secret(Method::POST, &of(TERMINALS_PATH, NAME), None);

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(json_of(&refused)[REASON_FIELD], NOT_RUNNING);
    }
}
