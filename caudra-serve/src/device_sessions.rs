//! What each signed-in device keeps about each session, beside its follows:
//! when it last looked at the session. A session counts as looked at when any
//! signed-in device looked, so the app and the web agree on what is new.
//! The file keeps the marks per device, so a device's own settings for a
//! session can sit beside them, and a sign-out drops them all.
//!
//! - `GET /api/devices/self/seen` answers `{"since", "seen": [{"node",
//!   "session", "at"}]}`, in Unix milliseconds: when the calling device
//!   signed in, before which nothing counts as new to it, and the latest look
//!   at each session by any signed-in device.
//! - `PUT /api/devices/self/seen/{node}/{session}` records that the calling
//!   device looked at the session now and answers `{"at"}`: 404 for a
//!   session id that cannot be one, 400 for a node id too long to be one.
//!
//! Only a device may call them.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{Path as RoutePath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use caudra_storage::atomic_write_permissions;
use caudra_storage::id::SessionId;
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ServeError;
use crate::auth::Principal;
use crate::devices::{DeviceId, off_workers};
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const SEEN_PATH: &str = "/api/devices/self/seen";
pub(crate) const LOOK_PATH: &str = "/api/devices/self/seen/{node}/{session}";
pub(crate) const DEVICE_SESSIONS_FILE: &str = "device-sessions.json";
const FILE_MODE: u32 = 0o600;
/// The most sessions one device keeps marks for. Past it, the session
/// looked at longest ago is forgotten, and reads as never looked at.
pub(crate) const MAX_SESSIONS: usize = 512;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_NODE_BYTES: usize = 128;
pub(crate) const NOT_A_DEVICE: &str =
    "Only a signed-in device keeps what it looked at; sign in from the app or a browser first\n";
pub(crate) const NOT_A_SESSION: &str = "No session can have that id\n";
pub(crate) const NOT_A_NODE: &str = "No node can have that id\n";
const SIGNED_OUT: &str = "This device was signed out; sign in again\n";
const NOT_SAVED: &str = "The look could not be saved; the server's log says why\n";

/// What one device keeps about one session.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SessionMarks {
    node: String,
    session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<Timestamp>,
}

#[derive(Default, Serialize, Deserialize)]
struct DeviceMarks {
    #[serde(default)]
    sessions: Vec<SessionMarks>,
}

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    devices: HashMap<DeviceId, DeviceMarks>,
}

/// The latest look at one session, by any device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Seen {
    pub node: String,
    pub session: SessionId,
    /// Unix milliseconds.
    pub at: i64,
}

#[derive(Serialize)]
struct SeenReply {
    since: i64,
    seen: Vec<Seen>,
}

#[derive(Serialize)]
struct LookReply {
    at: i64,
}

/// The marks of every signed-in device, and the file that keeps them across
/// restarts.
pub(crate) struct DeviceSessions {
    path: PathBuf,
    kept: Mutex<Kept>,
    /// Taken for each write, so writes land in the order their changes were
    /// made and readers wait only for the change itself.
    saving: Mutex<()>,
}

impl DeviceSessions {
    /// Reads the marks kept in `directory`. A file that cannot be read or
    /// parsed is started over, as every session then reads as looked at
    /// only before its device signed in.
    pub(crate) fn load(directory: &Path) -> Self {
        let path = directory.join(DEVICE_SESSIONS_FILE);
        let kept = read(&path).unwrap_or_else(|error| {
            tracing::warn!(path = %path.display(), %error, "unreadable device session marks; starting over");
            Kept::default()
        });
        Self {
            path,
            kept: Mutex::new(kept),
            saving: Mutex::new(()),
        }
    }

    /// The latest look at each session by any device `signed_in` admits.
    pub(crate) fn seen(&self, signed_in: impl Fn(&DeviceId) -> bool) -> Vec<Seen> {
        let kept = self.kept();
        let mut latest: HashMap<(&str, SessionId), Timestamp> = HashMap::new();
        for (_, device) in kept.devices.iter().filter(|(id, _)| signed_in(id)) {
            for marks in &device.sessions {
                let Some(seen) = marks.seen else { continue };
                latest
                    .entry((&marks.node, marks.session))
                    .and_modify(|at| *at = (*at).max(seen))
                    .or_insert(seen);
            }
        }
        let mut seen: Vec<Seen> = latest
            .into_iter()
            .map(|((node, session), at)| Seen {
                node: node.to_owned(),
                session,
                at: at.as_millisecond(),
            })
            .collect();
        seen.sort_by_key(|seen| Reverse(seen.at));
        seen
    }

    /// Records that `device` looked at `session` on `node` at `at`, drops
    /// the marks of every device `signed_in` refuses, and writes the file.
    pub(crate) fn look(
        &self,
        device: DeviceId,
        node: String,
        session: SessionId,
        at: Timestamp,
        signed_in: impl Fn(&DeviceId) -> bool,
    ) -> Result<(), ServeError> {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let json = {
            let mut kept = self.kept();
            kept.devices.retain(|id, _| signed_in(id));
            let sessions = &mut kept.devices.entry(device).or_default().sessions;
            match sessions
                .iter_mut()
                .find(|marks| marks.node == node && marks.session == session)
            {
                Some(marks) => marks.seen = Some(at),
                None => sessions.push(SessionMarks {
                    node,
                    session,
                    seen: Some(at),
                }),
            }
            if sessions.len() > MAX_SESSIONS {
                sessions.sort_by_key(|marks| Reverse(marks.seen));
                sessions.truncate(MAX_SESSIONS);
            }
            serde_json::to_vec(&*kept).map_err(|source| ServeError::Record {
                path: self.path.clone(),
                source,
            })?
        };
        atomic_write_permissions(&self.path, &json, FILE_MODE)?;
        Ok(())
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Opens the file without following a link. A missing file keeps nothing.
fn read(path: &Path) -> io::Result<Kept> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Kept::default()),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(SEEN_PATH, get(seen))
        .route(LOOK_PATH, put(look))
}

fn device(principal: Principal) -> Result<DeviceId, (StatusCode, &'static str)> {
    match principal {
        Principal::Device(id) => Ok(id),
        Principal::Cli | Principal::Node(_) => Err((StatusCode::FORBIDDEN, NOT_A_DEVICE)),
    }
}

async fn seen(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let devices = state.auth.devices();
    let now = Timestamp::now();
    let Some(since) = devices.signed_in_at(&id, now) else {
        return (StatusCode::UNAUTHORIZED, SIGNED_OUT).into_response();
    };
    Json(SeenReply {
        since: since.as_millisecond(),
        seen: state
            .device_sessions
            .seen(|device| devices.signed_in_at(device, now).is_some()),
    })
    .into_response()
}

async fn look(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(lifetime): Extension<Lifetime>,
    RoutePath((node, session)): RoutePath<(String, String)>,
) -> Response {
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(session) = session.parse::<SessionId>() else {
        return (StatusCode::NOT_FOUND, NOT_A_SESSION).into_response();
    };
    if node.is_empty() || node.len() > MAX_NODE_BYTES {
        return (StatusCode::BAD_REQUEST, NOT_A_NODE).into_response();
    }
    let at = Timestamp::now();
    let saved = off_workers(&lifetime, move || {
        let devices = state.auth.devices();
        state.device_sessions.look(id, node, session, at, |device| {
            devices.signed_in_at(device, at).is_some()
        })
    })
    .await;
    match saved {
        Ok(Ok(())) => Json(LookReply {
            at: at.as_millisecond(),
        })
        .into_response(),
        Ok(Err(error)) => {
            tracing::error!(%error, "could not save a look at a session");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "saving a look at a session did not finish");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_storage::id::SessionId;
    use http::{Method, StatusCode};
    use jiff::{SignedDuration, Timestamp};
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        DEVICE_SESSIONS_FILE, DeviceSessions, LOOK_PATH, MAX_NODE_BYTES, MAX_SESSIONS,
        NOT_A_DEVICE, NOT_A_NODE, NOT_A_SESSION, SEEN_PATH,
    };
    use crate::devices::DeviceId;
    use crate::instance::SERVE_DIRECTORY;
    use crate::node::SELF_NODE;
    use crate::test_server::TestServer;

    const SINCE_FIELD: &str = "since";
    const SEEN_FIELD: &str = "seen";
    const AT_FIELD: &str = "at";
    const NODE_FIELD: &str = "node";
    const SESSION_FIELD: &str = "session";
    const NODE_PLACEHOLDER: &str = "{node}";
    const SESSION_PLACEHOLDER: &str = "{session}";
    const NOT_AN_ID: &str = "not-a-session";
    const GARBLED: &str = "{ not json";
    const DEVICE_ID: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const OTHER_DEVICE_ID: &str = "AQEBAQEBAQEBAQEBAQEBAQ";
    const WALL_SECONDS: i64 = 1_795_000_000;

    fn look_path(node: &str, session: &str) -> String {
        LOOK_PATH
            .replace(NODE_PLACEHOLDER, node)
            .replace(SESSION_PLACEHOLDER, session)
    }

    fn look(server: &TestServer, token: &str, session: SessionId) -> i64 {
        let reply = server.send(
            Method::PUT,
            &look_path(SELF_NODE, &session.to_string()),
            |request| request.bearer_auth(token),
        );
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str::<Value>(&reply.body).unwrap()[AT_FIELD]
            .as_i64()
            .unwrap()
    }

    fn seen(server: &TestServer, token: &str) -> Value {
        let reply = server.send(Method::GET, SEEN_PATH, |request| request.bearer_auth(token));
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn looked_at(listed: &Value, session: SessionId) -> Option<i64> {
        listed[SEEN_FIELD]
            .as_array()
            .unwrap()
            .iter()
            .find(|seen| {
                seen[SESSION_FIELD] == session.to_string() && seen[NODE_FIELD] == SELF_NODE
            })
            .map(|seen| seen[AT_FIELD].as_i64().unwrap())
    }

    #[test]
    fn a_look_from_one_device_is_what_every_device_reads() {
        let server = TestServer::start();
        let phone = server.device_token();
        let browser = server.device_token();
        let session = SessionId::generate();

        let before = seen(&server, &phone);
        let on_the_browser = look(&server, &browser, session);
        let after_the_browser = seen(&server, &phone);
        let on_the_phone = look(&server, &phone, session);

        assert!(before[SINCE_FIELD].as_i64().unwrap() > 0);
        assert_eq!(looked_at(&before, session), None);
        assert_eq!(looked_at(&after_the_browser, session), Some(on_the_browser));
        assert_eq!(
            looked_at(&seen(&server, &browser), session),
            Some(on_the_phone)
        );
        assert!(on_the_phone >= on_the_browser);
    }

    #[test]
    fn looks_survive_a_restart() {
        let server = TestServer::start();
        let token = server.device_token();
        let session = SessionId::generate();
        let at = look(&server, &token, session);

        let server = server.restart();

        assert_eq!(looked_at(&seen(&server, &token), session), Some(at));
    }

    #[test]
    fn a_signed_out_device_s_looks_are_forgotten() {
        let server = TestServer::start();
        let phone = server.device_token();
        let browser = server.device_token();
        let session = SessionId::generate();
        look(&server, &browser, session);

        server.sign_out(&server.device_id(&browser));

        assert_eq!(looked_at(&seen(&server, &phone), session), None);
    }

    #[test_case(Method::GET, SEEN_PATH.to_owned() ; "list")]
    #[test_case(Method::PUT, look_path(SELF_NODE, &SessionId::generate().to_string()) ; "look")]
    fn only_a_device_keeps_looks(method: Method, path: String) {
        let server = TestServer::start();
        let secret = server.server.secret().expose().to_owned();

        let reply = server.send(method, &path, |request| request.bearer_auth(secret));

        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.body, NOT_A_DEVICE);
    }

    #[test_case(SELF_NODE.to_owned(), NOT_AN_ID.to_owned(), StatusCode::NOT_FOUND, NOT_A_SESSION ; "not_a_session")]
    #[test_case("n".repeat(MAX_NODE_BYTES + 1), SessionId::generate().to_string(), StatusCode::BAD_REQUEST, NOT_A_NODE ; "node_too_long")]
    fn a_look_at_what_cannot_be_a_session_is_refused(
        node: String,
        session: String,
        status: StatusCode,
        body: &str,
    ) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::PUT, &look_path(&node, &session), |request| {
            request.bearer_auth(token)
        });

        assert_eq!(reply.status, status);
        assert_eq!(reply.body, body);
    }

    fn device(id: &str) -> DeviceId {
        DeviceId::try_from(id.to_owned()).unwrap()
    }

    fn wall(offset: i64) -> Timestamp {
        Timestamp::from_second(WALL_SECONDS).unwrap() + SignedDuration::from_secs(offset)
    }

    #[test]
    fn a_device_forgets_the_session_it_looked_at_longest_ago() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());
        let sessions: Vec<SessionId> = (0..=MAX_SESSIONS).map(|_| SessionId::generate()).collect();
        for (offset, session) in (0_i64..).zip(&sessions) {
            marks
                .look(
                    device(DEVICE_ID),
                    SELF_NODE.to_owned(),
                    *session,
                    wall(offset),
                    |_| true,
                )
                .unwrap();
        }

        let kept = DeviceSessions::load(dir.path()).seen(|_| true);

        assert_eq!(kept.len(), MAX_SESSIONS);
        assert!(kept.iter().all(|seen| seen.session != sessions[0]));
        assert_eq!(kept[0].session, sessions[MAX_SESSIONS]);
    }

    #[test]
    fn the_latest_look_of_the_devices_signed_in_wins() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());
        let session = SessionId::generate();
        marks
            .look(
                device(DEVICE_ID),
                SELF_NODE.to_owned(),
                session,
                wall(0),
                |_| true,
            )
            .unwrap();
        marks
            .look(
                device(OTHER_DEVICE_ID),
                SELF_NODE.to_owned(),
                session,
                wall(1),
                |_| true,
            )
            .unwrap();

        let both = marks.seen(|_| true);
        let first_only = marks.seen(|id| *id == device(DEVICE_ID));

        assert_eq!(both[0].at, wall(1).as_millisecond());
        assert_eq!(first_only[0].at, wall(0).as_millisecond());
    }

    #[test]
    fn an_unreadable_file_starts_over() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(DEVICE_SESSIONS_FILE), GARBLED).unwrap();

        assert!(DeviceSessions::load(dir.path()).seen(|_| true).is_empty());
    }

    #[test]
    fn the_file_is_kept_beside_the_device_list() {
        let server = TestServer::start();
        let token = server.device_token();

        look(&server, &token, SessionId::generate());

        assert!(
            server
                .state_dir
                .persistent_path()
                .join(SERVE_DIRECTORY)
                .join(DEVICE_SESSIONS_FILE)
                .is_file()
        );
    }
}
