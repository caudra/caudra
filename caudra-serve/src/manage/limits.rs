//! `manage/limits`: the node's link limits, which the hub that manages it
//! sets: the directories a hub's sessions, files and terminals stay in,
//! whether a hub may start sessions, the highest permission mode, and the
//! services a hub reaches. `GET` says which limits hold and whose they are,
//! and `PATCH` replaces the requester's, against the store revision it read:
//! the managing hub's across a link, the machine's own on the hub's own
//! node while no other hub manages it. A node that no hub manages refuses
//! them to every hub, so the limits stay its own. A write never goes ahead
//! without the store's file lock, saves each root resolved, and answers
//! whether the answering process applied it. Every running process applies
//! a change without a restart.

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
use caudra_link::{HubTrust, LinkError};
use caudra_storage::private_file::PrivateFileError;
use http::header::{ETAG, IF_MATCH};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::task::{self, JoinError};

use super::settings::{
    INVALID_BODY_KIND, INVALID_KIND, KEYS_HEADER, REVISION_REQUIRED_KIND, STALE_KIND,
    WRITE_FAILED_KIND, quoted, refused,
};
use super::{LOCK_UNAVAILABLE_KIND, ManageGuard, ManageRefusal, Managers};
use crate::link::limits_in_force;
use crate::node::NodeState;

pub(crate) const LIMITS_PATH: &str = "/manage/limits";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "limits.read";
pub(super) const WRITE_OPERATION: &str = "limits.write";
const KEYS_SEPARATOR: &str = ",";
const QUOTE: char = '"';
const REVISION_REQUIRED: &str = "Send the ETag the limits were read with in If-Match";
const STALE: &str =
    "The link limits changed since they were read. Read them again and make the change again";
const INVALID_BODY: &str = "Send {\"limits\": {...}} with roots, allow_new_sessions, max_permission_mode and services, each null to unset it";
const RELATIVE_ROOT: &str = "Each root must be an absolute path";
const UNRESOLVED_ROOT: &str = "A root does not exist on this node";
const UNREADABLE: &str = "This node's link limits file does not load, so it cannot be changed here";
const NOT_MOVED: &str = "This node's caudra.toml still sets its link limits under [link]. Start Caudra on the node, or run caudra config migrate there, to move them";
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
    /// Whether a hub other than the requester manages the node, so the
    /// requester cannot change its limits.
    pub managed_elsewhere: bool,
    /// After a write, whether the answering process holds its hubs to the
    /// saved limits. False when they saved but did not read there, which
    /// leaves its hubs nothing to reach until they do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<bool>,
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

async fn read(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
) -> Response {
    let answered =
        task::spawn_blocking(move || reply(&store(&state)?.load()?, &state, &guard)).await;
    answer(answered)
}

async fn write(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(expected) = headers.get(IF_MATCH) else {
        return refused(
            StatusCode::PRECONDITION_REQUIRED,
            REVISION_REQUIRED.to_owned(),
            REVISION_REQUIRED_KIND,
        );
    };
    let Some(expected) = strong_revision(expected) else {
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
    let committed = task::spawn_blocking(move || {
        let mut touched = limits.set_keys().collect::<Vec<_>>();
        let saved = save(&state, &guard, expected, limits, &mut touched);
        (saved, touched)
    })
    .await;
    let (answered, touched) = match committed {
        Ok((saved, touched)) => (Ok(saved), touched),
        Err(error) => (Err(error), Vec::new()),
    };
    let mut response = answer(answered);
    if let Ok(keys) = HeaderValue::from_str(&touched.join(KEYS_SEPARATOR)) {
        response.headers_mut().insert(KEYS_HEADER, keys);
    }
    response
}

/// The revision a strong `If-Match` validator names, written as the read's
/// `ETag`: quoted, never weak.
fn strong_revision(value: &HeaderValue) -> Option<u64> {
    let named = value
        .to_str()
        .ok()?
        .strip_prefix(QUOTE)?
        .strip_suffix(QUOTE)?;
    named
        .parse::<u64>()
        .ok()
        .filter(|revision| revision.to_string() == named)
}

/// Saves `limits` as the requester's set while the store is at revision
/// `expected`, naming in `touched` each key it changes, cleared ones
/// included.
fn save(
    state: &NodeState,
    guard: &ManageGuard,
    expected: u64,
    limits: LinkLimits,
    touched: &mut Vec<&'static str>,
) -> Result<LimitsReply, Failure> {
    if let Some(problem) = problem(&limits) {
        return Err(Failure::Invalid(problem));
    }
    let limits = limits.canonical();
    let store = store(state)?;
    let current = store.load()?;
    let replaced = match guard.managing_hub() {
        Some((hub, enrollment)) => current
            .managed_by(hub, &enrollment.tenure().to_string())
            .cloned()
            .unwrap_or_default(),
        None => current.own,
    };
    *touched = replaced.changed_keys(&limits).collect();
    let saved = guard
        .commit(|| match guard.managing_hub() {
            Some((hub, enrollment)) => Ok(store.set_managed(
                Some(expected),
                HubLimits {
                    hub: hub.to_owned(),
                    tenure: enrollment.tenure().to_string(),
                    limits,
                },
            )?),
            None => save_own(state, &store, expected, limits),
        })
        .map_err(Failure::Refused)??;
    let applied = state.limits.as_ref().map(|limits| match limits.apply() {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, "saved link limits did not apply to this process");
            false
        }
    });
    Ok(LimitsReply {
        applied,
        ..reply(&saved, state, guard)?
    })
}

/// Saves the machine's own limits while no hub manages it, holding off a
/// hand-over until they are saved.
fn save_own(
    state: &NodeState,
    store: &LimitsStore,
    expected: u64,
    limits: LinkLimits,
) -> Result<StoredLimits, Failure> {
    let mut saved = None;
    let unmanaged = managers(state)?
        .while_unmanaged(&mut || saved = Some(store.set_own(Some(expected), limits.clone())))
        .map_err(unconfirmed)?;
    match saved {
        Some(saved) if unmanaged => Ok(saved?),
        _ => Err(Failure::ManagedElsewhere),
    }
}

fn root(state: &NodeState) -> Result<PathBuf, PrivateFileError> {
    Ok(state.state_dir.persistent_path().canonicalize()?)
}

fn store(state: &NodeState) -> Result<LimitsStore, LimitsError> {
    LimitsStore::open(&root(state)?)
}

/// The node's pins: the ones it checks management against across a link,
/// else the state's own.
fn managers(state: &NodeState) -> Result<Managers, Failure> {
    match &state.managers {
        Some(managers) => Ok(Arc::clone(managers)),
        None => Ok(Arc::new(
            HubTrust::open(&root(state).map_err(LimitsError::from)?).map_err(unconfirmed)?,
        )),
    }
}

fn unconfirmed(error: LinkError) -> Failure {
    Failure::Refused(ManageRefusal::Unconfirmed(error))
}

/// What a read answers of `stored`, with the hub that manages the node now,
/// for the requester `guard` let in.
fn reply(
    stored: &StoredLimits,
    state: &NodeState,
    guard: &ManageGuard,
) -> Result<LimitsReply, Failure> {
    let managing = managers(state)?.managing().map_err(unconfirmed)?;
    let (effective, source) = limits_in_force(stored, managing.as_ref());
    Ok(LimitsReply {
        revision: stored.revision.to_string(),
        source,
        effective: effective.clone(),
        own: stored.own.clone(),
        managed: managing
            .as_ref()
            .and_then(|(hub, enrollment)| stored.managed_by(hub, &enrollment.tenure().to_string()))
            .cloned(),
        managed_elsewhere: guard.managing_hub().is_none() && managing.is_some(),
        applied: None,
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
        LimitsError::NotMoved => {
            tracing::warn!(%error, "{NOT_SAVED}");
            refused(StatusCode::CONFLICT, NOT_MOVED.to_owned(), UNREADABLE_KIND)
        }
        LimitsError::Corrupt | LimitsError::Version(_) | LimitsError::Legacy(_) => {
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
    use std::fs;
    use std::io::ErrorKind;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::sync::Mutex;

    use axum::body::to_bytes;
    use caudra_config::link_limits::{LimitsError, LimitsStore};
    use caudra_link::{AddressKind, HubPin, HubTrust, Management, NodeIdentity, TrustState};
    use caudra_storage::private_file::PrivateFileError;
    use futures_lite::future;
    use http::header::IF_MATCH;
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;
    use tracing_subscriber::fmt::MakeWriter;

    use super::{LIMITS_PATH, LimitsReply, WRITE_OPERATION, refusal};
    use crate::test_server::{Reply, TestServer, private_dir, self_path};

    const KIND_FIELD: &str = "kind";
    const LOCK_UNAVAILABLE_KIND: &str = "config_lock_unavailable";
    const STALE_KIND: &str = "stale_revision";
    const INVALID_KIND: &str = "invalid";
    const MANAGED_ELSEWHERE_KIND: &str = "managed_elsewhere";
    const FIRST_REVISION: &str = "0";
    const RELATIVE_ROOT: &str = "projects";
    const MISSING_ROOT: &str = "/caudra-test-missing-root";
    const CLEARED_KEYS: &str = "max_permission_mode,services";
    const MANAGED_A_NODE: &str = "a request managed a node";
    const TARGET: &str = "target";
    const LINK: &str = "link";
    const HUB: &str = "elsewhere";
    const HUB_ADDRESS: &str = "https://localhost/link";

    fn write_matching(server: &TestServer, if_match: &str, limits: Value) -> Reply {
        let token = server.device_token();
        server.send(Method::PATCH, &self_path(LIMITS_PATH), |request| {
            request
                .bearer_auth(&token)
                .header(IF_MATCH, if_match)
                .json(&json!({ "limits": limits }))
        })
    }

    fn write(server: &TestServer, revision: &str, limits: Value) -> Reply {
        write_matching(server, &format!("\"{revision}\""), limits)
    }

    fn read(server: &TestServer) -> LimitsReply {
        let token = server.device_token();
        let reply = server.send(Method::GET, &self_path(LIMITS_PATH), |request| {
            request.bearer_auth(&token)
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn kind(reply: &Reply) -> Value {
        serde_json::from_str::<Value>(&reply.body).unwrap()[KIND_FIELD].clone()
    }

    fn stored(server: &TestServer) -> LimitsStore {
        let root = server.state_dir.persistent_path().canonicalize().unwrap();
        LimitsStore::open(&root).unwrap()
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
        assert!(!saved.managed_elsewhere);
        let stored = stored(&server).load().unwrap();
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

    #[test_case("W/\"0\"" ; "weak")]
    #[test_case("0" ; "unquoted")]
    #[test_case("\"+0\"" ; "spelled_otherwise")]
    fn only_the_etag_the_read_gave_matches(if_match: &str) {
        let server = TestServer::start();

        let reply = write_matching(&server, if_match, json!({ "max_permission_mode": "ask" }));

        assert_eq!(
            reply.status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), STALE_KIND);
        assert_eq!(stored(&server).load().unwrap().revision, 0);
    }

    #[test]
    fn a_reset_names_each_key_it_clears() {
        static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        )
        .unwrap();
        let server = TestServer::start();
        let set = write(
            &server,
            FIRST_REVISION,
            json!({ "max_permission_mode": "ask", "services": ["terminal"] }),
        );
        let revision = serde_json::from_str::<LimitsReply>(&set.body)
            .unwrap()
            .revision;

        let reset = write(&server, &revision, json!({}));

        assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
        let logs = String::from_utf8(LOGS.lock().unwrap().clone()).unwrap();
        let audited = logs
            .lines()
            .rfind(|line| line.contains(MANAGED_A_NODE) && line.contains(WRITE_OPERATION))
            .unwrap_or_default();
        assert!(
            audited.contains(&format!("keys=\"{CLEARED_KEYS}\"")),
            "{logs}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_root_is_saved_as_it_resolves() {
        let server = TestServer::start();
        let directory = private_dir();
        let target = directory.path().join(TARGET);
        fs::create_dir(&target).unwrap();
        let link = directory.path().join(LINK);
        symlink(&target, &link).unwrap();

        let reply = write(&server, FIRST_REVISION, json!({ "roots": [link] }));

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            stored(&server).load().unwrap().own.roots,
            Some(vec![target.canonicalize().unwrap()])
        );
    }

    #[test]
    fn the_hubs_own_node_keeps_its_limits_while_another_hub_manages_it() {
        let server = TestServer::start();
        let root = server.state_dir.persistent_path().canonicalize().unwrap();
        HubTrust::open(&root)
            .unwrap()
            .save(&HubPin {
                id: HUB.to_owned(),
                url: HUB_ADDRESS.to_owned(),
                url_kind: AddressKind::Direct,
                addresses: Vec::new(),
                label: HUB.to_owned(),
                identity: NodeIdentity::generate().unwrap().public().clone(),
                state: TrustState::Active,
                created_at: 0,
                expires_at: None,
                revoked_at: None,
                management: Management::Managing,
            })
            .unwrap();

        let shown = read(&server);
        let refused = write(
            &server,
            FIRST_REVISION,
            json!({ "max_permission_mode": "ask" }),
        );

        assert!(shown.managed_elsewhere);
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(kind(&refused), MANAGED_ELSEWHERE_KIND);
        assert_eq!(stored(&server).load().unwrap().revision, 0);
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
