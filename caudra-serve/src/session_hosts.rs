//! The session hosts that run new local chats in processes of their own,
//! which the server's owner lists, starts, stops and restarts.
//!
//! - `GET /api/session-hosts` answers [`SessionHosts`]: whether new chats
//!   get a host, the build a new host runs, and each host.
//! - `POST /api/session-hosts` takes a [`HostRequest`] and answers
//!   [`HostResults`], one per session it acted on, each with why it did
//!   not when it did not: 400 for a body it cannot read or a target it
//!   refuses, 409 with why the hosts cannot be reached.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use caudra_storage::id::SessionId;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::devices::off_workers;
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const SESSION_HOSTS_PATH: &str = "/api/session-hosts";
pub(crate) const UNREADABLE_REQUEST: &str =
    "Send a JSON object with action (start, stop, or restart) and either session or idle\n";
pub(crate) const BOTH_TARGETS: &str = "Name one session or set idle, not both\n";
pub(crate) const NO_TARGET: &str = "Name the session, or set idle to act on every idle host\n";
pub(crate) const IDLE_START: &str =
    "Start takes one session. Only stop and restart act on every idle host\n";
pub(crate) const FORCE_ONE: &str = "Only a stop or restart of one session takes force\n";
const NOT_FINISHED: &str = "The session hosts did not answer. The server's log says why\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostAction {
    Start,
    Stop,
    Restart,
}

/// What to do to one session's host, or with `idle`, to every idle host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRequest {
    pub action: HostAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    #[serde(default)]
    pub idle: bool,
    /// Stops the session's host even while it works.
    #[serde(default)]
    pub force: bool,
}

impl HostRequest {
    /// Why the request names no target this server acts on, `Ok` when it
    /// names exactly one, which `force` narrows to a host that runs.
    pub fn check(&self) -> Result<(), &'static str> {
        match (&self.session, self.idle) {
            (Some(_), true) => Err(BOTH_TARGETS),
            (None, false) => Err(NO_TARGET),
            (None, true) if self.action == HostAction::Start => Err(IDLE_START),
            (session, _)
                if self.force && (session.is_none() || self.action == HostAction::Start) =>
            {
                Err(FORCE_ONE)
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostState {
    Running,
    Stopped,
    Sleeping,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHost {
    pub session: SessionId,
    pub state: HostState,
    pub busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
}

/// Whether new chats get a host of their own, the build a new host runs,
/// and each host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHosts {
    pub enabled: bool,
    pub build: String,
    pub hosts: Vec<SessionHost>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostResult {
    pub session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostResults {
    pub results: Vec<HostResult>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(SESSION_HOSTS_PATH, get(list).post(act))
}

async fn list(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
) -> Response {
    answer(state, &lifetime, None).await
}

async fn act(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    request: Result<Json<HostRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = request else {
        return (StatusCode::BAD_REQUEST, UNREADABLE_REQUEST).into_response();
    };
    if let Err(refusal) = request.check() {
        return (StatusCode::BAD_REQUEST, refusal).into_response();
    }
    answer(state, &lifetime, Some(request)).await
}

async fn answer(
    state: Arc<AppState>,
    lifetime: &Lifetime,
    request: Option<HostRequest>,
) -> Response {
    match off_workers(lifetime, move || state.host.session_hosts(request)).await {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(reason)) => (StatusCode::CONFLICT, reason).into_response(),
        Err(error) => {
            tracing::error!(%error, "a session host request did not finish");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_FINISHED).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::SessionId;
    use serde_json::json;
    use test_case::test_case;

    use super::{BOTH_TARGETS, FORCE_ONE, HostAction, HostRequest, IDLE_START, NO_TARGET};

    fn request(action: HostAction, session: bool, idle: bool) -> HostRequest {
        HostRequest {
            action,
            session: session.then(SessionId::generate),
            idle,
            force: false,
        }
    }

    #[test_case(HostAction::Start, true, false, Ok(()) ; "start_one")]
    #[test_case(HostAction::Stop, true, false, Ok(()) ; "stop_one")]
    #[test_case(HostAction::Restart, false, true, Ok(()) ; "restart_idle")]
    #[test_case(HostAction::Stop, false, true, Ok(()) ; "stop_idle")]
    #[test_case(HostAction::Start, false, true, Err(IDLE_START) ; "start_idle")]
    #[test_case(HostAction::Stop, true, true, Err(BOTH_TARGETS) ; "both_targets")]
    #[test_case(HostAction::Restart, false, false, Err(NO_TARGET) ; "no_target")]
    fn a_request_names_exactly_one_target(
        action: HostAction,
        session: bool,
        idle: bool,
        checked: Result<(), &str>,
    ) {
        assert_eq!(request(action, session, idle).check(), checked);
    }

    #[test_case(HostAction::Stop, true, Ok(()) ; "stop_one")]
    #[test_case(HostAction::Restart, true, Ok(()) ; "restart_one")]
    #[test_case(HostAction::Start, true, Err(FORCE_ONE) ; "start_one")]
    #[test_case(HostAction::Restart, false, Err(FORCE_ONE) ; "restart_idle")]
    fn force_takes_one_running_host(action: HostAction, session: bool, checked: Result<(), &str>) {
        let forced = HostRequest {
            force: true,
            ..request(action, session, !session)
        };
        assert_eq!(forced.check(), checked);
    }

    #[test]
    fn a_request_reads_from_the_documented_shape() {
        let session = SessionId::generate();

        let read: HostRequest =
            serde_json::from_value(json!({ "action": "restart", "session": session })).unwrap();

        assert_eq!(
            read,
            HostRequest {
                action: HostAction::Restart,
                session: Some(session),
                idle: false,
                force: false,
            }
        );
    }
}
