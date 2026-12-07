//! What each signed-in device keeps about each session, beside its follows:
//! when it last looked at the session, and whether it mutes or snoozes the
//! session's notifications. A session counts as looked at when any
//! signed-in device looked, so the app and the web agree on what is new.
//! The file keeps the marks per device, beside the device's own
//! notification policy ([`crate::notification_policy`]), and a sign-out
//! drops them all at once.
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
use std::ops::Not;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{Path as RoutePath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use caudra_storage::atomic_write_permissions;
use caudra_storage::id::{Node, SessionId, deserialize_canonical};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::ServeError;
use crate::auth::Principal;
use crate::devices::{DeviceId, off_workers};
use crate::lifetime::Lifetime;
use crate::node::canonical_node;
use crate::notification_policy::{DevicePolicy, SessionPolicy};
use crate::routes::AppState;

pub(crate) const SEEN_PATH: &str = "/api/devices/self/seen";
pub(crate) const LOOK_PATH: &str = "/api/devices/self/seen/{node}/{session}";
pub(crate) const DEVICE_SESSIONS_FILE: &str = "device-sessions.json";
const FILE_MODE: u32 = 0o600;
/// The most sessions one device keeps marks for. Past it, the session
/// looked at longest ago is forgotten, and reads as never looked at. A
/// session muted or snoozed is never forgotten for one only looked at.
pub(crate) const MAX_SESSIONS: usize = 512;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MAX_NODE_BYTES: usize = 128;
pub(crate) const NOT_A_DEVICE: &str =
    "Only a signed-in device keeps what it looked at; sign in from the app or a browser first\n";
pub(crate) const NOT_A_SESSION: &str = "No session can have that id\n";
pub(crate) const NOT_A_NODE: &str = "No node can have that id\n";
pub(crate) const SIGNED_OUT: &str = "This device was signed out. Sign in again\n";
const NOT_SAVED: &str = "The look could not be saved. The server's log says why\n";

/// Why a change to a device's marks was not kept.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MarksRefusal {
    #[error("the device was signed out")]
    SignedOut,
    #[error("the device mutes or snoozes {MAX_SESSIONS} sessions already")]
    TooManySilenced,
    #[error(transparent)]
    NotSaved(#[from] ServeError),
}

/// What one device keeps about one session.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SessionMarks {
    #[serde(deserialize_with = "deserialize_canonical::<Node, _>")]
    node: String,
    session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Not::not")]
    muted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snoozed_until: Option<Timestamp>,
}

impl SessionMarks {
    fn notifications(&self) -> SessionPolicy {
        SessionPolicy {
            muted: self.muted,
            snoozed_until: self.snoozed_until,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct DeviceMarks {
    #[serde(default)]
    sessions: Vec<SessionMarks>,
    #[serde(default, skip_serializing_if = "DevicePolicy::is_default")]
    notifications: DevicePolicy,
}

impl DeviceMarks {
    /// Drops snoozes over by `now` and sessions that keep nothing, then the
    /// sessions looked at longest ago past [`MAX_SESSIONS`]. Refuses to
    /// keep more muted or snoozed sessions than that.
    fn prune(&mut self, now: Timestamp) -> Result<(), MarksRefusal> {
        let sessions = &mut self.sessions;
        for marks in sessions.iter_mut() {
            marks.snoozed_until = marks.snoozed_until.filter(|until| *until > now);
        }
        sessions.retain(|marks| marks.seen.is_some() || marks.notifications().holds(now));
        if sessions.len() <= MAX_SESSIONS {
            return Ok(());
        }
        let silenced = sessions
            .iter()
            .filter(|marks| marks.notifications().holds(now))
            .count();
        if silenced > MAX_SESSIONS {
            return Err(MarksRefusal::TooManySilenced);
        }
        sessions.sort_by_key(|marks| {
            (
                Reverse(marks.notifications().holds(now)),
                Reverse(marks.seen),
            )
        });
        sessions.truncate(MAX_SESSIONS);
        Ok(())
    }

    fn session(&mut self, node: String, session: SessionId) -> &mut SessionMarks {
        let index = match self
            .sessions
            .iter()
            .position(|marks| marks.node == node && marks.session == session)
        {
            Some(index) => index,
            None => {
                self.sessions.push(SessionMarks {
                    node,
                    session,
                    seen: None,
                    muted: false,
                    snoozed_until: None,
                });
                self.sessions.len() - 1
            }
        };
        &mut self.sessions[index]
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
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
    /// Told when a device changes its notification settings.
    notifications_changed: Notify,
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
            notifications_changed: Notify::new(),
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
    ) -> Result<(), MarksRefusal> {
        self.change(device, at, signed_in, |marks| {
            marks.session(node, session).seen = Some(at);
        })
    }

    /// Resolves once a device changed its notification settings since the
    /// last call.
    pub(crate) async fn notifications_changed(&self) {
        self.notifications_changed.notified().await;
    }

    /// What `device` set for its notifications, and for each session it
    /// mutes or snoozes past `now`.
    pub(crate) fn notifications(
        &self,
        device: &DeviceId,
        now: Timestamp,
    ) -> (DevicePolicy, Vec<(String, SessionId, SessionPolicy)>) {
        let kept = self.kept();
        let Some(marks) = kept.devices.get(device) else {
            return Default::default();
        };
        let sessions = marks
            .sessions
            .iter()
            .filter(|marks| marks.notifications().holds(now))
            .map(|marks| (marks.node.clone(), marks.session, marks.notifications()))
            .collect();
        (marks.notifications.clone(), sessions)
    }

    /// What `device` set for its notifications.
    pub(crate) fn device_policy(&self, device: &DeviceId) -> DevicePolicy {
        self.kept()
            .devices
            .get(device)
            .map(|marks| marks.notifications.clone())
            .unwrap_or_default()
    }

    /// What `device` set for its notifications, and for `session` on `node`.
    pub(crate) fn policy(
        &self,
        device: &DeviceId,
        node: &str,
        session: SessionId,
    ) -> (DevicePolicy, SessionPolicy) {
        let kept = self.kept();
        let Some(marks) = kept.devices.get(device) else {
            return Default::default();
        };
        let session = marks
            .sessions
            .iter()
            .find(|marks| marks.node == node && marks.session == session)
            .map(SessionMarks::notifications)
            .unwrap_or_default();
        (marks.notifications.clone(), session)
    }

    /// Keeps `policy` as `device`'s, as [`look`](Self::look) keeps a look.
    pub(crate) fn set_policy(
        &self,
        device: DeviceId,
        policy: DevicePolicy,
        now: Timestamp,
        signed_in: impl Fn(&DeviceId) -> bool,
    ) -> Result<(), MarksRefusal> {
        self.change(device, now, signed_in, |marks| marks.notifications = policy)?;
        self.notifications_changed.notify_one();
        Ok(())
    }

    /// Keeps `setting` as what `device` set for `session` on `node`, as
    /// [`look`](Self::look) keeps a look.
    pub(crate) fn set_session(
        &self,
        device: DeviceId,
        node: String,
        session: SessionId,
        setting: SessionPolicy,
        now: Timestamp,
        signed_in: impl Fn(&DeviceId) -> bool,
    ) -> Result<(), MarksRefusal> {
        self.change(device, now, signed_in, |marks| {
            let marks = marks.session(node, session);
            marks.muted = setting.muted;
            marks.snoozed_until = setting.snoozed_until;
        })?;
        self.notifications_changed.notify_one();
        Ok(())
    }

    /// Drops the marks and notification policy of every device `signed_in`
    /// refuses at once, as a sign-out must, then writes the file.
    pub(crate) fn forget(&self, signed_in: impl Fn(&DeviceId) -> bool) -> Result<(), ServeError> {
        let _saving = self.saving();
        let json = {
            let mut kept = self.kept();
            let before = kept.devices.len();
            kept.devices.retain(|id, _| signed_in(id));
            if kept.devices.len() == before {
                return Ok(());
            }
            self.encode(&kept)?
        };
        atomic_write_permissions(&self.path, &json, FILE_MODE)?;
        Ok(())
    }

    /// Applies `change` to a copy of `device`'s marks, drops the marks of
    /// every device `signed_in` refuses, prunes the copy, and writes the
    /// file. Only a written copy replaces what the server goes by. A device
    /// signed out by the time the write's turn comes is refused, so a
    /// change in flight cannot bring back marks its sign-out dropped.
    fn change(
        &self,
        device: DeviceId,
        now: Timestamp,
        signed_in: impl Fn(&DeviceId) -> bool,
        change: impl FnOnce(&mut DeviceMarks),
    ) -> Result<(), MarksRefusal> {
        let _saving = self.saving();
        if !signed_in(&device) {
            return Err(MarksRefusal::SignedOut);
        }
        let mut candidate = self.kept().clone();
        candidate.devices.retain(|id, _| signed_in(id));
        let marks = candidate.devices.entry(device).or_default();
        change(marks);
        marks.prune(now)?;
        let json = self.encode(&candidate)?;
        atomic_write_permissions(&self.path, &json, FILE_MODE).map_err(ServeError::from)?;
        *self.kept() = candidate;
        Ok(())
    }

    fn encode(&self, kept: &Kept) -> Result<Vec<u8>, ServeError> {
        serde_json::to_vec(kept).map_err(|source| ServeError::Record {
            path: self.path.clone(),
            source,
        })
    }

    fn saving(&self) -> MutexGuard<'_, ()> {
        self.saving.lock().unwrap_or_else(PoisonError::into_inner)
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

/// Drops at once what devices signed out by now kept, as each sign-out
/// must. A file that cannot be written then is written at the next change.
pub(crate) fn forget_signed_out(state: &AppState) {
    let devices = state.auth.devices();
    let now = Timestamp::now();
    if let Err(error) = state
        .device_sessions
        .forget(|device| devices.signed_in_at(device, now).is_some())
    {
        tracing::error!(%error, "could not write the marks of signed-out devices");
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(SEEN_PATH, get(seen))
        .route(LOOK_PATH, put(look))
}

fn device(principal: Principal) -> Result<DeviceId, (StatusCode, &'static str)> {
    match principal {
        Principal::Device(id) => Ok(id),
        Principal::Cli | Principal::Hub(_) => Err((StatusCode::FORBIDDEN, NOT_A_DEVICE)),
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
    let node = canonical_node(&node);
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
        Ok(Err(MarksRefusal::SignedOut)) => (StatusCode::UNAUTHORIZED, SIGNED_OUT).into_response(),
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

    use futures_lite::future::{block_on, poll_once};

    use super::{
        DEVICE_SESSIONS_FILE, DeviceSessions, LOOK_PATH, MAX_NODE_BYTES, MAX_SESSIONS,
        MarksRefusal, NOT_A_DEVICE, NOT_A_NODE, NOT_A_SESSION, SEEN_PATH,
    };
    use crate::devices::{DEVICES_PATH, DeviceId};
    use crate::instance::SERVE_DIRECTORY;
    use crate::node::SELF_NODE;
    use crate::notification_policy::NOTIFICATIONS_PATH;
    use crate::notification_policy::{Completions, DevicePolicy, SessionPolicy};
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
    const LEGACY_NODE: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const NODE_ID: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const MUTED: SessionPolicy = SessionPolicy {
        muted: true,
        snoozed_until: None,
    };

    #[derive(Debug)]
    enum SignOut {
        One,
        Every,
    }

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
    fn a_signed_out_device_s_notification_policy_is_forgotten() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());
        let session = SessionId::generate();
        let digest = DevicePolicy {
            completions: Completions::Digest,
            ..DevicePolicy::default()
        };
        marks
            .set_policy(device(DEVICE_ID), digest.clone(), wall(0), |_| true)
            .unwrap();
        marks
            .set_session(
                device(DEVICE_ID),
                SELF_NODE.to_owned(),
                session,
                MUTED,
                wall(0),
                |_| true,
            )
            .unwrap();
        assert_eq!(
            marks.policy(&device(DEVICE_ID), SELF_NODE, session),
            (digest, MUTED)
        );

        marks
            .look(
                device(OTHER_DEVICE_ID),
                SELF_NODE.to_owned(),
                session,
                wall(1),
                |id| *id == device(OTHER_DEVICE_ID),
            )
            .unwrap();

        let kept = DeviceSessions::load(dir.path());
        assert_eq!(
            kept.policy(&device(DEVICE_ID), SELF_NODE, session),
            Default::default()
        );
    }

    #[test]
    fn a_muted_session_outlasts_the_sessions_looked_at() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());
        let muted = SessionId::generate();
        marks
            .set_session(
                device(DEVICE_ID),
                SELF_NODE.to_owned(),
                muted,
                MUTED,
                wall(0),
                |_| true,
            )
            .unwrap();
        for offset in 1..=i64::try_from(MAX_SESSIONS).unwrap() {
            marks
                .look(
                    device(DEVICE_ID),
                    SELF_NODE.to_owned(),
                    SessionId::generate(),
                    wall(offset),
                    |_| true,
                )
                .unwrap();
        }

        let kept = DeviceSessions::load(dir.path());

        assert_eq!(kept.policy(&device(DEVICE_ID), SELF_NODE, muted).1, MUTED);
        assert_eq!(kept.seen(|_| true).len(), MAX_SESSIONS - 1);
    }

    #[test]
    fn an_ended_snooze_is_dropped_at_the_next_write() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());
        let session = SessionId::generate();
        let snoozed = SessionPolicy {
            muted: false,
            snoozed_until: Some(wall(1)),
        };
        marks
            .set_session(
                device(DEVICE_ID),
                SELF_NODE.to_owned(),
                session,
                snoozed,
                wall(0),
                |_| true,
            )
            .unwrap();
        assert_eq!(marks.notifications(&device(DEVICE_ID), wall(0)).1.len(), 1);

        marks
            .set_policy(device(DEVICE_ID), DevicePolicy::default(), wall(1), |_| {
                true
            })
            .unwrap();

        assert_eq!(
            DeviceSessions::load(dir.path()).policy(&device(DEVICE_ID), SELF_NODE, session),
            Default::default()
        );
    }

    fn digest() -> DevicePolicy {
        DevicePolicy {
            completions: Completions::Digest,
            ..DevicePolicy::default()
        }
    }

    fn kept_file(server: &TestServer) -> String {
        fs::read_to_string(
            server
                .state_dir
                .persistent_path()
                .join(SERVE_DIRECTORY)
                .join(DEVICE_SESSIONS_FILE),
        )
        .unwrap()
    }

    #[test_case(SignOut::One ; "one_device")]
    #[test_case(SignOut::Every ; "every_device")]
    fn a_sign_out_forgets_the_device_s_settings_at_once(sign_out: SignOut) {
        let server = TestServer::start();
        let token = server.device_token();
        let id = server.device_id(&token);
        let reply = server.send(Method::PUT, NOTIFICATIONS_PATH, |request| {
            request.bearer_auth(&token).json(&digest())
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(kept_file(&server).contains(&id));

        match sign_out {
            SignOut::One => server.sign_out(&id),
            SignOut::Every => {
                let secret = server.server.secret().expose().to_owned();
                let reply = server.send(Method::DELETE, DEVICES_PATH, |request| {
                    request.bearer_auth(secret)
                });
                assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
            }
        }

        assert!(!kept_file(&server).contains(&id));
    }

    #[test]
    fn a_change_whose_device_signed_out_meanwhile_is_refused() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());

        let refused = marks.set_policy(device(DEVICE_ID), digest(), wall(0), |_| false);

        assert!(
            matches!(refused, Err(MarksRefusal::SignedOut)),
            "{refused:?}"
        );
        assert_eq!(
            marks.device_policy(&device(DEVICE_ID)),
            DevicePolicy::default()
        );
        assert!(!dir.path().join(DEVICE_SESSIONS_FILE).exists());
    }

    #[test]
    fn a_change_that_cannot_be_written_changes_nothing() {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join(DEVICE_SESSIONS_FILE)).unwrap();
        let marks = DeviceSessions::load(dir.path());

        let refused = marks.set_policy(device(DEVICE_ID), digest(), wall(0), |_| true);

        assert!(
            matches!(refused, Err(MarksRefusal::NotSaved(_))),
            "{refused:?}"
        );
        assert_eq!(
            marks.device_policy(&device(DEVICE_ID)),
            DevicePolicy::default()
        );
    }

    #[test]
    fn a_session_silenced_past_the_most_kept_is_refused() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());
        let mute = |session| {
            marks.set_session(
                device(DEVICE_ID),
                SELF_NODE.to_owned(),
                session,
                MUTED,
                wall(0),
                |_| true,
            )
        };
        for _ in 0..MAX_SESSIONS {
            mute(SessionId::generate()).unwrap();
        }
        let one_too_many = SessionId::generate();

        let refused = mute(one_too_many);

        assert!(
            matches!(refused, Err(MarksRefusal::TooManySilenced)),
            "{refused:?}"
        );
        assert_eq!(
            marks.notifications(&device(DEVICE_ID), wall(0)).1.len(),
            MAX_SESSIONS
        );
        assert_eq!(
            marks.policy(&device(DEVICE_ID), SELF_NODE, one_too_many).1,
            SessionPolicy::default()
        );
    }

    #[test]
    fn a_settings_change_wakes_the_notifier() {
        let dir = TempDir::new().unwrap();
        let marks = DeviceSessions::load(dir.path());
        assert!(block_on(poll_once(marks.notifications_changed())).is_none());

        marks
            .set_policy(device(DEVICE_ID), digest(), wall(0), |_| true)
            .unwrap();

        assert!(block_on(poll_once(marks.notifications_changed())).is_some());
    }

    #[test]
    fn a_look_kept_under_a_legacy_node_id_reads_under_its_node_id() {
        let dir = TempDir::new().unwrap();
        let session = SessionId::generate();
        DeviceSessions::load(dir.path())
            .look(
                device(DEVICE_ID),
                LEGACY_NODE.to_owned(),
                session,
                wall(0),
                |_| true,
            )
            .unwrap();

        let kept = DeviceSessions::load(dir.path()).seen(|_| true);

        assert_eq!(
            kept.iter()
                .map(|seen| seen.node.as_str())
                .collect::<Vec<_>>(),
            [NODE_ID]
        );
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
