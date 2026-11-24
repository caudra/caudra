//! The name the hub goes by on every device signed in to it: the machine's
//! host name until one is chosen. `serve/hub.json` keeps the chosen name,
//! and the server's info carries it as `name`.
//!
//! - `PATCH /api/hub` takes `{"label": …}`, a name or null for the host
//!   name, and answers the server's info: 400 for a body it cannot read,
//!   422 for a name it refuses. Every open event stream hears the new info.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::response::{IntoResponse, Response};
use axum::routing::patch;
use axum::{Extension, Json, Router};
use caudra_link::control::NodeLabel;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::devices::off_workers;
use crate::lifetime::Lifetime;
use crate::routes::{AppState, ServerInfo};

pub(crate) const HUB_PATH: &str = "/api/hub";
pub(crate) const HUB_NAME_VERSION: u32 = 1;
const HUB_FILE: &str = "hub.json";
const HUB_FILE_LIMIT: usize = 4 * 1024;
pub(crate) const UNREADABLE_NAME: &str =
    "Send a JSON object with label: a name, or null for the host name\n";
pub(crate) const INVALID_NAME: &str =
    "A name needs 1 to 64 characters, not all spaces, with no control characters\n";
const NOT_SAVED: &str = "The name could not be saved. The server's log says why\n";

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<NodeLabel>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum HubNameError {
    #[error(transparent)]
    File(#[from] PrivateFileError),
    #[error("serve/hub.json is not valid JSON of its kind: {0}")]
    Corrupt(#[from] serde_json::Error),
    #[error("serve/hub.json has version {0}, which this build does not read")]
    Version(u32),
}

#[derive(Deserialize)]
struct Rename {
    label: Option<String>,
}

/// The hub's name, and the server's info that carries it to every reader.
pub(crate) struct HubName {
    file: PrivateFile,
    info: watch::Sender<ServerInfo>,
    /// Held by each write, so two renames never meet at the file's lock.
    writing: Mutex<()>,
}

impl HubName {
    /// The name `serve_directory` keeps, else the host name `info` holds.
    /// A file it cannot read leaves the host name until a rename replaces
    /// it.
    pub(crate) fn open(serve_directory: &Path, info: ServerInfo) -> Result<Self, PrivateFileError> {
        let file = PrivateFile::new(serve_directory.join(HUB_FILE), HUB_FILE_LIMIT)?;
        let chosen = load(&file).unwrap_or_else(|error| {
            tracing::warn!(%error, "the hub goes by its host name");
            None
        });
        let named = ServerInfo {
            name: name(&info, chosen),
            ..info
        };
        Ok(Self {
            file,
            info: watch::Sender::new(named),
            writing: Mutex::default(),
        })
    }

    pub(crate) fn info(&self) -> ServerInfo {
        self.info.borrow().clone()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<ServerInfo> {
        self.info.subscribe()
    }

    /// Saves `label` as the hub's name, `None` for the host name, and
    /// answers the info that now carries it. A file it cannot read stays as
    /// it is.
    pub(crate) fn set(&self, label: Option<NodeLabel>) -> Result<ServerInfo, HubNameError> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let snapshot = self.file.load()?;
        decode(snapshot.data.as_deref())?;
        let stored = Stored {
            version: HUB_NAME_VERSION,
            label: label.clone(),
        };
        self.file
            .compare_exchange(&snapshot.revision, Some(&serde_json::to_vec(&stored)?))?;
        self.info.send_modify(|info| info.name = name(info, label));
        Ok(self.info())
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(HUB_PATH, patch(rename))
}

async fn rename(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    rename: Result<Json<Rename>, JsonRejection>,
) -> Response {
    let Ok(Json(Rename { label })) = rename else {
        return (StatusCode::BAD_REQUEST, UNREADABLE_NAME).into_response();
    };
    let Ok(label) = label
        .map(|label| label.trim().parse::<NodeLabel>())
        .transpose()
    else {
        return (StatusCode::UNPROCESSABLE_ENTITY, INVALID_NAME).into_response();
    };
    match off_workers(&lifetime, move || state.hub_name.set(label)).await {
        Ok(Ok(info)) => Json(info).into_response(),
        Ok(Err(error)) => {
            tracing::error!(%error, "could not save the hub's name");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "a rename of the hub did not finish");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
    }
}

fn name(info: &ServerInfo, chosen: Option<NodeLabel>) -> Option<String> {
    chosen.map(String::from).or_else(|| info.host.clone())
}

fn load(file: &PrivateFile) -> Result<Option<NodeLabel>, HubNameError> {
    decode(file.load()?.data.as_deref())
}

fn decode(data: Option<&[u8]>) -> Result<Option<NodeLabel>, HubNameError> {
    let Some(data) = data else {
        return Ok(None);
    };
    let stored: Stored = serde_json::from_slice(data)?;
    if stored.version != HUB_NAME_VERSION {
        return Err(HubNameError::Version(stored.version));
    }
    Ok(stored.label)
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    use caudra_link::control::MAX_LABEL_CHARS;
    use http::Method;
    use serde_json::{Value, json};
    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use super::*;
    use crate::link;
    use crate::routes::INFO_PATH;
    use crate::test_server::TestServer;

    const PRIVATE_MODE: u32 = 0o700;
    const HOST: &str = "build-box";
    const CHOSEN: &str = "Studio";
    const NAME_FIELD: &str = "name";
    const HOST_FIELD: &str = "host";
    const LABEL_FIELD: &str = "label";
    const VERSION_FIELD: &str = "version";
    const NEWER_RELEASE: u32 = HUB_NAME_VERSION + 1;

    fn info() -> ServerInfo {
        ServerInfo {
            host: Some(HOST.to_owned()),
            ..ServerInfo::default()
        }
    }

    fn private_dir() -> TempDir {
        Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_MODE))
            .tempdir()
            .unwrap()
    }

    fn label(text: &str) -> Option<NodeLabel> {
        Some(text.parse().unwrap())
    }

    #[test]
    fn the_hub_goes_by_its_host_name_until_one_is_chosen() {
        let dir = private_dir();

        let hub = HubName::open(dir.path(), info()).unwrap();

        assert_eq!(hub.info().name.as_deref(), Some(HOST));
    }

    #[test]
    fn a_chosen_name_survives_a_restart_and_null_brings_back_the_host_name() {
        let dir = private_dir();
        let hub = HubName::open(dir.path(), info()).unwrap();

        let renamed = hub.set(label(CHOSEN)).unwrap();
        let reopened = HubName::open(dir.path(), info()).unwrap();

        assert_eq!(renamed.name.as_deref(), Some(CHOSEN));
        assert_eq!(renamed.host.as_deref(), Some(HOST));
        assert_eq!(reopened.info().name.as_deref(), Some(CHOSEN));

        reopened.set(None).unwrap();

        assert_eq!(
            HubName::open(dir.path(), info())
                .unwrap()
                .info()
                .name
                .as_deref(),
            Some(HOST)
        );
    }

    #[test]
    fn a_rename_tells_every_subscriber() {
        let dir = private_dir();
        let hub = HubName::open(dir.path(), info()).unwrap();
        let mut told = hub.subscribe();

        hub.set(label(CHOSEN)).unwrap();

        assert!(told.has_changed().unwrap());
        assert_eq!(told.borrow_and_update().name.as_deref(), Some(CHOSEN));
    }

    #[test]
    fn a_file_from_a_newer_build_is_neither_read_nor_overwritten() {
        let dir = private_dir();
        let hub = HubName::open(dir.path(), info()).unwrap();
        hub.set(None).unwrap();
        let newer = json!({ VERSION_FIELD: NEWER_RELEASE, LABEL_FIELD: CHOSEN }).to_string();
        fs::write(dir.path().join(HUB_FILE), &newer).unwrap();

        let reopened = HubName::open(dir.path(), info()).unwrap();

        assert_eq!(reopened.info().name.as_deref(), Some(HOST));
        assert!(matches!(
            reopened.set(label(CHOSEN)),
            Err(HubNameError::Version(NEWER_RELEASE))
        ));
        assert_eq!(
            fs::read_to_string(dir.path().join(HUB_FILE)).unwrap(),
            newer
        );
    }

    fn rename(server: &TestServer, body: &Value) -> (StatusCode, String) {
        let reply = server.send(Method::PATCH, HUB_PATH, |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .json(body)
        });
        (reply.status, reply.body)
    }

    fn info_of(server: &TestServer) -> Value {
        let reply = server.send(Method::GET, INFO_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        serde_json::from_str(&reply.body).unwrap()
    }

    #[test]
    fn info_names_the_hub_as_renamed_and_keeps_the_host_name() {
        let server = TestServer::start();

        let (status, body) = rename(&server, &json!({ LABEL_FIELD: format!("  {CHOSEN}  ") }));
        let renamed: Value = serde_json::from_str(&body).unwrap();

        assert_eq!(status, StatusCode::OK);
        assert_eq!(renamed[NAME_FIELD], CHOSEN);
        let info = info_of(&server);
        assert_eq!(info[NAME_FIELD], CHOSEN);
        assert_eq!(info[HOST_FIELD].as_str(), link::machine_name().as_deref());

        let (status, _) = rename(&server, &json!({ LABEL_FIELD: null }));

        assert_eq!(status, StatusCode::OK);
        assert_eq!(info_of(&server)[NAME_FIELD], info_of(&server)[HOST_FIELD]);
    }

    #[test_case(json!({ LABEL_FIELD: "   " }), StatusCode::UNPROCESSABLE_ENTITY, INVALID_NAME ; "only_spaces")]
    #[test_case(json!({ LABEL_FIELD: "n".repeat(MAX_LABEL_CHARS + 1) }), StatusCode::UNPROCESSABLE_ENTITY, INVALID_NAME ; "too_long")]
    #[test_case(json!({ LABEL_FIELD: "a\nb" }), StatusCode::UNPROCESSABLE_ENTITY, INVALID_NAME ; "a_control_character")]
    #[test_case(json!({ LABEL_FIELD: 7 }), StatusCode::BAD_REQUEST, UNREADABLE_NAME ; "not_text")]
    fn a_name_it_cannot_take_is_refused(body: Value, status: StatusCode, why: &str) {
        let server = TestServer::start();
        let before = info_of(&server);

        assert_eq!(rename(&server, &body), (status, why.to_owned()));
        assert_eq!(info_of(&server)[NAME_FIELD], before[NAME_FIELD]);
    }
}
