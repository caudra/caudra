//! `manage/limits`: the node's link limits, which the hub that manages it
//! sets: the directories a hub's sessions, files and terminals stay in,
//! whether a hub may start sessions, the highest permission mode, and the
//! services a hub reaches. `GET` says which limits hold and whose they are,
//! and `PATCH` replaces the requester's, against the store revision it read:
//! the managing hub's across a link, the machine's own on the hub's own
//! node while no other hub manages it. A node that no hub manages refuses
//! them to every hub, so the limits stay its own. A write never goes ahead
//! without the store's file lock. Every running process applies a change
//! without a restart, the answering one before it replies.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use caudra_config::link_limits::{
    HubLimits, LimitsError, LimitsSource, LimitsStore, LinkLimits, ROOTS_KEY, StoredLimits,
};
use caudra_link::{Enrollment, HubTrust};
use caudra_storage::private_file::PrivateFileError;
use http::header::ETAG;
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::task::{self, JoinError};

use super::settings::{
    INVALID_BODY_KIND, INVALID_KIND, KEYS_HEADER, REVISION_REQUIRED_KIND, STALE_KIND,
    WRITE_FAILED_KIND, if_match, quoted, refused,
};
use super::{LOCK_UNAVAILABLE_KIND, ManageGuard, ManageRefusal};
use crate::link::now_ms;
use crate::node::NodeState;

pub(crate) const LIMITS_PATH: &str = "/manage/limits";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "limits.read";
pub(super) const WRITE_OPERATION: &str = "limits.write";
const KEYS_SEPARATOR: &str = ",";
const REVISION_REQUIRED: &str = "Send the revision the limits were read at in If-Match";
const STALE: &str =
    "The link limits changed since they were read. Read them again and make the change again";
const INVALID_BODY: &str = "Send {\"limits\": {...}} with roots, allow_new_sessions, max_permission_mode and services, each null to unset it";
const RELATIVE_ROOT: &str = "Each root must be an absolute path";
const UNRESOLVED_ROOT: &str = "A root does not exist on this node";
const UNREADABLE: &str = "This node's link limits file does not load, so it cannot be changed here";
const UNREADABLE_KIND: &str = "limits_unreadable";
const WRITE_FAILED: &str = "The node could not save its link limits";
const NOT_SAVED: &str = "link limits not saved";
const MANAGED_ELSEWHERE: &str = "Another hub manages this machine and sets its link limits";
const MANAGED_ELSEWHERE_KIND: &str = "managed_elsewhere";
const LOCK_UNAVAILABLE: &str =
    "This node could not lock its link limits file, so nothing was saved. Try again";

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct LimitsReply {
    pub revision: String,
    pub source: LimitsSource,
    /// The limits that hold, each key left null taking every process's
    /// default.
    pub effective: LinkLimits,
    pub own: LinkLimits,
    /// What the hub that manages the node set, null until it sets them.
    pub managed: Option<LinkLimits>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    limits: LinkLimits,
}

/// Why one key of a write does not fit, never with its value.
#[derive(Serialize)]
struct Problem {
    key: &'static str,
    message: &'static str,
}

#[derive(Serialize)]
struct Invalid {
    error: &'static str,
    kind: &'static str,
    errors: Vec<Problem>,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new().route(LIMITS_PATH, get(read).patch(write))
}

/// Why a request did not get its answer.
enum Failure {
    Limits(LimitsError),
    Refused(ManageRefusal),
    Invalid(Problem),
    /// A write on the hub's own node while another hub manages it.
    ManagedElsewhere,
}

impl From<LimitsError> for Failure {
    fn from(error: LimitsError) -> Self {
        Self::Limits(error)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Limits(error) => refusal(&error),
            Self::Refused(refusal) => refusal.into_response(),
            Self::ManagedElsewhere => refused(
                StatusCode::CONFLICT,
                MANAGED_ELSEWHERE.to_owned(),
                MANAGED_ELSEWHERE_KIND,
            ),
            Self::Invalid(problem) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(Invalid {
                    error: problem.message,
                    kind: INVALID_KIND,
                    errors: vec![problem],
                }),
            )
                .into_response(),
        }
    }
}

async fn read(State(state): State<Arc<NodeState>>) -> Response {
    let answered = task::spawn_blocking(move || reply(&store(&state)?.load()?, &state)).await;
    answer(answered)
}

async fn write(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(expected) = if_match(&headers) else {
        return refused(
            StatusCode::PRECONDITION_REQUIRED,
            REVISION_REQUIRED.to_owned(),
            REVISION_REQUIRED_KIND,
        );
    };
    let Ok(expected) = expected.parse::<u64>() else {
        return refused(
            StatusCode::PRECONDITION_FAILED,
            STALE.to_owned(),
            STALE_KIND,
        );
    };
    let Ok(Patch { limits }) = serde_json::from_slice::<Patch>(&body) else {
        return refused(
            StatusCode::BAD_REQUEST,
            INVALID_BODY.to_owned(),
            INVALID_BODY_KIND,
        );
    };
    let named = limits.set_keys().collect::<Vec<_>>().join(KEYS_SEPARATOR);
    let committed = task::spawn_blocking(move || {
        if let Some(problem) = problem(&limits) {
            return Err(Failure::Invalid(problem));
        }
        let store = store(&state)?;
        let saved = guard
            .commit(|| match guard.managing_hub() {
                Some((hub, enrollment)) => Ok(store.set_managed(
                    Some(expected),
                    HubLimits {
                        hub: hub.to_owned(),
                        management_revision: enrollment.revision(),
                        limits,
                    },
                )?),
                None => match managing(&state)? {
                    Some(_) => Err(Failure::ManagedElsewhere),
                    None => Ok(store.set_own(Some(expected), limits)?),
                },
            })
            .map_err(Failure::Refused)??;
        if let Some(limits) = &state.limits
            && let Err(error) = limits.apply()
        {
            tracing::warn!(%error, "saved link limits did not apply to this process yet");
        }
        reply(&saved, &state)
    })
    .await;
    let mut response = answer(committed);
    if let Ok(keys) = HeaderValue::from_str(&named) {
        response.headers_mut().insert(KEYS_HEADER, keys);
    }
    response
}

fn root(state: &NodeState) -> Result<PathBuf, PrivateFileError> {
    Ok(state.state_dir.persistent_path().canonicalize()?)
}

fn store(state: &NodeState) -> Result<LimitsStore, LimitsError> {
    LimitsStore::open(&root(state)?)
}

/// The hub that manages the node now, as its pins say: the ones the node
/// checks management against across a link, else the state's own.
fn managing(state: &NodeState) -> Result<Option<(String, Enrollment)>, Failure> {
    let managing = match &state.managers {
        Some(managers) => managers.managing(),
        None => HubTrust::open(&root(state).map_err(LimitsError::from)?)
            .and_then(|trust| trust.managing_hub(now_ms())),
    };
    managing.map_err(|error| Failure::Refused(ManageRefusal::Unconfirmed(error)))
}

/// What a read answers of `stored`, with the hub that manages the node now.
fn reply(stored: &StoredLimits, state: &NodeState) -> Result<LimitsReply, Failure> {
    let managing = managing(state)?;
    let hub = managing.as_ref().map(|(hub, _)| hub.as_str());
    let (effective, source) = stored.in_force(hub);
    Ok(LimitsReply {
        revision: stored.revision.to_string(),
        source,
        effective: effective.clone(),
        own: stored.own.clone(),
        managed: hub.and_then(|hub| stored.managed_by(hub)).cloned(),
    })
}

fn answer(answered: Result<Result<LimitsReply, Failure>, JoinError>) -> Response {
    match answered {
        Ok(Ok(reply)) => ([(ETAG, quoted(&reply.revision))], Json(reply)).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => {
            tracing::error!(%error, "a link limits request did not finish");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Why `limits` cannot hold on this node: a root that is relative or does
/// not resolve here.
fn problem(limits: &LinkLimits) -> Option<Problem> {
    let message = limits.roots.iter().flatten().find_map(|root| {
        if !root.is_absolute() {
            Some(RELATIVE_ROOT)
        } else if root.canonicalize().is_err() {
            Some(UNRESOLVED_ROOT)
        } else {
            None
        }
    })?;
    Some(Problem {
        key: ROOTS_KEY,
        message,
    })
}

fn refusal(error: &LimitsError) -> Response {
    match error {
        LimitsError::Stale => refused(
            StatusCode::PRECONDITION_FAILED,
            STALE.to_owned(),
            STALE_KIND,
        ),
        LimitsError::RelativeRoot(_) => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            RELATIVE_ROOT.to_owned(),
            INVALID_KIND,
        ),
        LimitsError::Corrupt | LimitsError::Version(_) => {
            tracing::warn!(%error, "{NOT_SAVED}");
            refused(StatusCode::CONFLICT, UNREADABLE.to_owned(), UNREADABLE_KIND)
        }
        LimitsError::File(PrivateFileError::Busy | PrivateFileError::LockUnavailable(_)) => {
            tracing::warn!(%error, "{NOT_SAVED}");
            refused(
                StatusCode::SERVICE_UNAVAILABLE,
                LOCK_UNAVAILABLE.to_owned(),
                LOCK_UNAVAILABLE_KIND,
            )
        }
        LimitsError::File(_) | LimitsError::Config(_) => {
            tracing::error!(%error, "{NOT_SAVED}");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED.to_owned(),
                WRITE_FAILED_KIND,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use axum::body::to_bytes;
    use caudra_config::link_limits::{LimitsError, LimitsStore};
    use caudra_storage::private_file::PrivateFileError;
    use futures_lite::future;
    use http::header::IF_MATCH;
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{LIMITS_PATH, LimitsReply, refusal};
    use crate::test_server::{Reply, TestServer, self_path};

    const KIND_FIELD: &str = "kind";
    const LOCK_UNAVAILABLE_KIND: &str = "config_lock_unavailable";
    const STALE_KIND: &str = "stale_revision";
    const INVALID_KIND: &str = "invalid";
    const FIRST_REVISION: &str = "0";
    const RELATIVE_ROOT: &str = "projects";
    const MISSING_ROOT: &str = "/caudra-test-missing-root";

    fn write(server: &TestServer, revision: &str, limits: Value) -> Reply {
        let token = server.device_token();
        server.send(Method::PATCH, &self_path(LIMITS_PATH), |request| {
            request
                .bearer_auth(&token)
                .header(IF_MATCH, format!("\"{revision}\""))
                .json(&json!({ "limits": limits }))
        })
    }

    fn kind(reply: &Reply) -> Value {
        serde_json::from_str::<Value>(&reply.body).unwrap()[KIND_FIELD].clone()
    }

    #[test]
    fn the_hubs_own_node_sets_its_own_limits() {
        let server = TestServer::start();

        let reply = write(
            &server,
            FIRST_REVISION,
            json!({ "max_permission_mode": "ask", "services": ["terminal"] }),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let saved: LimitsReply = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(saved.effective, saved.own);
        assert_eq!(saved.managed, None);
        let root = server.state_dir.persistent_path().canonicalize().unwrap();
        let stored = LimitsStore::open(&root).unwrap().load().unwrap();
        assert_eq!(stored.own, saved.own);
        assert_eq!(stored.revision.to_string(), saved.revision);
        let again = write(&server, FIRST_REVISION, json!({}));
        assert_eq!(
            again.status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            again.body
        );
        assert_eq!(kind(&again), STALE_KIND);
    }

    #[test_case(RELATIVE_ROOT ; "relative")]
    #[test_case(MISSING_ROOT ; "missing")]
    fn a_root_that_does_not_resolve_here_is_refused(root: &str) {
        let server = TestServer::start();

        let reply = write(&server, FIRST_REVISION, json!({ "roots": [root] }));

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), INVALID_KIND);
    }

    #[test_case(PrivateFileError::LockUnavailable(ErrorKind::Unsupported) ; "the_filesystem_refuses_the_lock")]
    #[test_case(PrivateFileError::Busy ; "another_writer_keeps_it")]
    fn a_write_without_the_file_lock_answers_unavailable(error: PrivateFileError) {
        let response = refusal(&LimitsError::File(error));

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = future::block_on(to_bytes(response.into_body(), usize::MAX));
        let refused: Value = serde_json::from_slice(&body.unwrap()).unwrap();
        assert_eq!(refused[KIND_FIELD], LOCK_UNAVAILABLE_KIND);
    }
}
