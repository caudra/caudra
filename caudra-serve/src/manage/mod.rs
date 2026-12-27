//! `manage/`: what a node serves the hub that manages it, beside its
//! workloads: which management operations it answers, its provider accounts, and
//! its settings, its decision, embedding and image models, its link limits,
//! its shell environment and secrets, its skills, profiles and commands,
//! and the model speeds and task efficiency it measured.
//! The hub's own node serves them to the hub's command line and devices.
//! A node across a link serves them only to the hub its pin names its
//! managing hub, acting for someone. Management is not a workload, so
//! pausing and the services the link limits leave out keep it open.

pub(crate) mod efficiency;
pub(crate) mod env;
pub(crate) mod images;
pub(crate) mod library;
pub(crate) mod limits;
pub(crate) mod logins;
pub(crate) mod mcp;
pub(crate) mod memory;
pub(crate) mod models;
pub(crate) mod provider_accounts;
pub(crate) mod providers;
pub(crate) mod settings;
pub(crate) mod speed;
pub(crate) mod usage;
pub(crate) mod usage_merge;

use std::sync::Arc;

use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use caudra_config::link_limits;
use caudra_config::settings::SettingKey;
use caudra_link::{Enrollment, LinkError};
use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::json;
use tokio::task;

use crate::auth::Principal;
use crate::node::NodeState;

pub(crate) const CAPABILITIES_PATH: &str = "/manage/capabilities";
/// Raised whenever an operation's meaning changes. A new operation is only
/// listed.
pub(crate) const CAPABILITIES_VERSION: u32 = 1;
const OPERATIONS: [&str; 35] = [
    provider_accounts::READ_OPERATION,
    provider_accounts::REFRESH_OPERATION,
    provider_accounts::WRITE_OPERATION,
    logins::CHOICES_OPERATION,
    logins::BEGIN_OPERATION,
    logins::READ_OPERATION,
    logins::FINISH_OPERATION,
    logins::CANCEL_OPERATION,
    settings::READ_OPERATION,
    settings::WRITE_OPERATION,
    limits::READ_OPERATION,
    limits::WRITE_OPERATION,
    models::READ_OPERATION,
    models::WRITE_OPERATION,
    models::TEST_OPERATION,
    models::AVAILABLE_OPERATION,
    images::READ_OPERATION,
    images::WRITE_OPERATION,
    mcp::READ_OPERATION,
    mcp::WRITE_OPERATION,
    mcp::AUTH_OPERATION,
    usage::READ_OPERATION,
    usage_merge::WRITE_OPERATION,
    speed::READ_OPERATION,
    speed::RESET_OPERATION,
    efficiency::READ_OPERATION,
    env::READ_OPERATION,
    env::WRITE_OPERATION,
    env::REVEAL_OPERATION,
    library::READ_OPERATION,
    library::WRITE_OPERATION,
    memory::READ_OPERATION,
    memory::WRITE_OPERATION,
    providers::READ_OPERATION,
    providers::WRITE_OPERATION,
];
const CAPABILITIES_OPERATION: &str = "capabilities.read";
/// What the hub's audit log names a request no management route answers.
const UNKNOWN_OPERATION: &str = "unknown";
/// Each management route, and the operation the hub's audit log names it.
const ROUTE_OPERATIONS: [(Method, &str, &str); 73] = [
    (Method::GET, CAPABILITIES_PATH, CAPABILITIES_OPERATION),
    (Method::GET, usage::USAGE_PATH, usage::READ_OPERATION),
    (Method::GET, usage::SESSIONS_PATH, usage::READ_OPERATION),
    (Method::GET, usage::SESSION_PATH, usage::READ_OPERATION),
    (
        Method::POST,
        usage_merge::MERGE_PATH,
        usage_merge::WRITE_OPERATION,
    ),
    (
        Method::GET,
        usage_merge::TARGETS_PATH,
        usage::READ_OPERATION,
    ),
    (Method::GET, speed::SPEED_PATH, speed::READ_OPERATION),
    (Method::DELETE, speed::SPEED_PATH, speed::RESET_OPERATION),
    (Method::GET, speed::ENDPOINT_PATH, speed::READ_OPERATION),
    (Method::DELETE, speed::ENDPOINT_PATH, speed::RESET_OPERATION),
    (
        Method::GET,
        efficiency::EFFICIENCY_PATH,
        efficiency::READ_OPERATION,
    ),
    (
        Method::GET,
        provider_accounts::PROVIDER_ACCOUNTS_PATH,
        provider_accounts::READ_OPERATION,
    ),
    (
        Method::POST,
        provider_accounts::PROVIDER_ACCOUNTS_REFRESH_PATH,
        provider_accounts::REFRESH_OPERATION,
    ),
    (
        Method::PUT,
        provider_accounts::SWITCHING_PATH,
        provider_accounts::WRITE_OPERATION,
    ),
    (
        Method::PATCH,
        provider_accounts::PROVIDER_PATH,
        provider_accounts::WRITE_OPERATION,
    ),
    (
        Method::POST,
        provider_accounts::RENAME_PATH,
        provider_accounts::WRITE_OPERATION,
    ),
    (
        Method::GET,
        logins::LOGIN_CHOICES_PATH,
        logins::CHOICES_OPERATION,
    ),
    (Method::POST, logins::LOGINS_PATH, logins::BEGIN_OPERATION),
    (Method::GET, logins::LOGIN_PATH, logins::READ_OPERATION),
    (Method::DELETE, logins::LOGIN_PATH, logins::CANCEL_OPERATION),
    (
        Method::POST,
        logins::LOGIN_FINISH_PATH,
        logins::FINISH_OPERATION,
    ),
    (Method::GET, settings::SCHEMA_PATH, settings::READ_OPERATION),
    (
        Method::GET,
        settings::SETTINGS_PATH,
        settings::READ_OPERATION,
    ),
    (
        Method::PATCH,
        settings::SETTINGS_PATH,
        settings::WRITE_OPERATION,
    ),
    (Method::GET, limits::LIMITS_PATH, limits::READ_OPERATION),
    (Method::PATCH, limits::LIMITS_PATH, limits::WRITE_OPERATION),
    (Method::GET, models::MODELS_PATH, models::READ_OPERATION),
    (Method::PUT, models::CLASS_PATH, models::WRITE_OPERATION),
    (Method::PUT, models::ENDPOINT_PATH, models::WRITE_OPERATION),
    (
        Method::DELETE,
        models::ENDPOINT_PATH,
        models::WRITE_OPERATION,
    ),
    (Method::POST, models::RENAME_PATH, models::WRITE_OPERATION),
    (Method::POST, models::TEST_PATH, models::TEST_OPERATION),
    (
        Method::POST,
        models::AVAILABLE_PATH,
        models::AVAILABLE_OPERATION,
    ),
    (Method::GET, images::IMAGES_PATH, images::READ_OPERATION),
    (Method::PUT, images::IMAGES_PATH, images::WRITE_OPERATION),
    (Method::POST, images::AVAILABLE_PATH, images::READ_OPERATION),
    (Method::GET, mcp::MCP_PATH, mcp::READ_OPERATION),
    (Method::PUT, mcp::SERVER_PATH, mcp::WRITE_OPERATION),
    (Method::PATCH, mcp::SERVER_PATH, mcp::WRITE_OPERATION),
    (Method::DELETE, mcp::SERVER_PATH, mcp::WRITE_OPERATION),
    (Method::POST, mcp::RECONNECT_PATH, mcp::WRITE_OPERATION),
    (Method::POST, mcp::AUTH_PATH, mcp::AUTH_OPERATION),
    (Method::DELETE, mcp::AUTH_PATH, mcp::AUTH_OPERATION),
    (Method::POST, mcp::FINISH_PATH, mcp::AUTH_OPERATION),
    (Method::GET, env::ENV_PATH, env::READ_OPERATION),
    (Method::PATCH, env::ENV_PATH, env::WRITE_OPERATION),
    (Method::POST, env::REVEAL_PATH, env::REVEAL_OPERATION),
    (Method::POST, env::SECRETS_PATH, env::WRITE_OPERATION),
    (Method::DELETE, env::SECRETS_PATH, env::WRITE_OPERATION),
    (Method::POST, env::MOVE_PATH, env::WRITE_OPERATION),
    (Method::POST, env::RENEW_PATH, env::WRITE_OPERATION),
    (Method::GET, library::LIBRARY_PATH, library::READ_OPERATION),
    (Method::GET, library::ENTRY_PATH, library::READ_OPERATION),
    (Method::PUT, library::ENTRY_PATH, library::WRITE_OPERATION),
    (
        Method::DELETE,
        library::ENTRY_PATH,
        library::WRITE_OPERATION,
    ),
    (
        Method::GET,
        memory::COLLECTIONS_PATH,
        memory::READ_OPERATION,
    ),
    (Method::GET, memory::COLLECTION_PATH, memory::READ_OPERATION),
    (Method::GET, memory::PROJECTS_PATH, memory::READ_OPERATION),
    (Method::GET, memory::ACTIVITY_PATH, memory::READ_OPERATION),
    (Method::GET, memory::SEARCH_PATH, memory::READ_OPERATION),
    (Method::GET, memory::PLACEMENT_PATH, memory::READ_OPERATION),
    (
        Method::POST,
        memory::PLACEMENT_PATH,
        memory::WRITE_OPERATION,
    ),
    (
        Method::PATCH,
        memory::COLLECTION_PATH,
        memory::WRITE_OPERATION,
    ),
    (Method::GET, memory::NOTE_PATH, memory::READ_OPERATION),
    (Method::PUT, memory::NOTE_PATH, memory::WRITE_OPERATION),
    (Method::DELETE, memory::NOTE_PATH, memory::WRITE_OPERATION),
    (Method::POST, memory::BULK_PATH, memory::WRITE_OPERATION),
    (
        Method::GET,
        providers::PROVIDERS_PATH,
        providers::READ_OPERATION,
    ),
    (
        Method::GET,
        providers::SCHEMA_PATH,
        providers::READ_OPERATION,
    ),
    (
        Method::PUT,
        providers::PROVIDER_PATH,
        providers::WRITE_OPERATION,
    ),
    (
        Method::DELETE,
        providers::PROVIDER_PATH,
        providers::WRITE_OPERATION,
    ),
    (
        Method::PUT,
        providers::TEXT_PATH,
        providers::WRITE_OPERATION,
    ),
    (
        Method::POST,
        providers::RENAME_PATH,
        providers::WRITE_OPERATION,
    ),
];
const NOT_MANAGING: &str =
    "This node does not let the hub manage it. On the node, caudra link manage hands it management";
const NOT_MANAGING_KIND: &str = "not_managing";
const UNCONFIRMED: &str = "This node could not read which hub manages it. Try again";
const UNCONFIRMED_KIND: &str = "management_unconfirmed";
/// What a management write answers, as `503`, when the node's file lock
/// is unavailable: it never writes without it.
pub(crate) const LOCK_UNAVAILABLE_KIND: &str = "config_lock_unavailable";
const ERROR_FIELD: &str = "error";
const KIND_FIELD: &str = "kind";
/// A route segment that names any one segment, such as a login's id.
const PARAMETER_START: char = '{';
const PATH_SEPARATOR: char = '/';

/// The node's pins of its hubs, which name the hub that manages it.
/// Every call reads them, so async code calls it off the runtime's
/// workers.
pub(crate) trait Enrollments: Send + Sync {
    /// The enrollment under which the hub with the id `hub` manages this
    /// node now, `None` when it does not.
    fn enrollment(&self, hub: &str) -> Result<Option<Enrollment>, LinkError>;
    /// The id of the hub that manages this node now, with its enrollment,
    /// `None` when no hub does.
    fn managing(&self) -> Result<Option<(String, Enrollment)>, LinkError>;
    /// Runs `commit` while `hub` still manages this node under
    /// `enrollment`, with every write of the pins held off until it
    /// returns. False, without running it, once it does not.
    fn while_enrolled(
        &self,
        hub: &str,
        enrollment: &Enrollment,
        commit: &mut dyn FnMut(),
    ) -> Result<bool, LinkError>;
    /// Runs `commit` while no hub manages this node, with every write of
    /// the pins held off until it returns. False, without running it, while
    /// one does.
    fn while_unmanaged(&self, commit: &mut dyn FnMut()) -> Result<bool, LinkError>;
}

pub(crate) type Managers = Arc<dyn Enrollments>;

/// What let a management request in. A handler that changes the node
/// commits through it, so a hand-over that lands after the request was
/// let in refuses the change.
#[derive(Clone)]
pub(crate) enum ManageGuard {
    /// The hub's command line or a device, on the hub's own node.
    Own,
    /// The hub with the id `hub`, which managed this node under
    /// `enrollment` when the request came in.
    Hub {
        managers: Managers,
        hub: String,
        enrollment: Enrollment,
    },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ManageRefusal {
    #[error("{NOT_MANAGING}")]
    NotManaging,
    #[error("{UNCONFIRMED}")]
    Unconfirmed(LinkError),
}

impl ManageRefusal {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::NotManaging => NOT_MANAGING_KIND,
            Self::Unconfirmed(_) => UNCONFIRMED_KIND,
        }
    }
}

impl IntoResponse for ManageRefusal {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::NotManaging => StatusCode::FORBIDDEN,
            Self::Unconfirmed(error) => {
                tracing::warn!(%error, "could not confirm which hub manages this node");
                StatusCode::SERVICE_UNAVAILABLE
            }
        };
        (
            status,
            Json(json!({ ERROR_FIELD: self.to_string(), KIND_FIELD: self.kind() })),
        )
            .into_response()
    }
}

impl ManageGuard {
    /// The hub this guard let in, with the enrollment it held then, `None`
    /// on the hub's own node.
    pub(crate) fn managing_hub(&self) -> Option<(&str, &Enrollment)> {
        match self {
            Self::Own => None,
            Self::Hub {
                hub, enrollment, ..
            } => Some((hub, enrollment)),
        }
    }

    /// Runs `commit` while the hub this guard let in still manages the node
    /// as it did then, and holds off any hand-over until it returns. Once
    /// management moved or the hub's pin lapsed, refuses without running
    /// it. Blocks on the node's pins, so async code calls it off the
    /// runtime's workers.
    pub(crate) fn commit<T>(&self, commit: impl FnOnce() -> T) -> Result<T, ManageRefusal> {
        let Self::Hub {
            managers,
            hub,
            enrollment,
        } = self
        else {
            return Ok(commit());
        };
        let mut commit = Some(commit);
        let mut committed = None;
        let mut run = || committed = commit.take().map(|commit| commit());
        match managers.while_enrolled(hub, enrollment, &mut run) {
            Ok(true) => committed.ok_or(ManageRefusal::NotManaging),
            Ok(false) => Err(ManageRefusal::NotManaging),
            Err(error) => Err(ManageRefusal::Unconfirmed(error)),
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(serde::Deserialize, Debug, PartialEq))]
pub(crate) struct Capabilities {
    pub version: u32,
    pub operations: Vec<String>,
}

/// The management routes of a node whose managing hub `managers` names,
/// `None` for the hub's own node.
pub(crate) fn routes(managers: Option<Managers>) -> Router<Arc<NodeState>> {
    Router::new()
        .route(CAPABILITIES_PATH, get(capabilities))
        .merge(provider_accounts::routes())
        .merge(usage::routes())
        .merge(usage_merge::routes())
        .merge(speed::routes())
        .merge(efficiency::routes())
        .merge(logins::routes())
        .merge(settings::routes())
        .merge(limits::routes())
        .merge(models::routes())
        .merge(images::routes())
        .merge(mcp::routes())
        .merge(env::routes())
        .merge(library::routes())
        .merge(memory::routes())
        .merge(providers::routes())
        .route_layer(middleware::from_fn(
            move |principal: Extension<Principal>, request: Request, next: Next| {
                managed_only(managers.clone(), principal.0, request, next)
            },
        ))
}

/// The operation a `method` request for `path`, relative to a node's
/// prefix, asks of the node, as the hub's audit log names it. Never the
/// path itself, which the caller chose.
pub(crate) fn operation(method: &Method, path: &str) -> &'static str {
    ROUTE_OPERATIONS
        .iter()
        .find(|(routed, route, _)| routed == method && routes_to(route, path))
        .map_or(UNKNOWN_OPERATION, |(_, _, operation)| operation)
}

/// Whether `route`, whose `{…}` segments take any one segment, answers `path`.
fn routes_to(route: &str, path: &str) -> bool {
    let mut route = route
        .trim_start_matches(PATH_SEPARATOR)
        .split(PATH_SEPARATOR);
    let mut path = path
        .trim_start_matches(PATH_SEPARATOR)
        .split(PATH_SEPARATOR);
    loop {
        match (route.next(), path.next()) {
            (None, None) => return true,
            (Some(routed), Some(asked))
                if routed == asked
                    || (routed.starts_with(PARAMETER_START) && !asked.is_empty()) => {}
            _ => return false,
        }
    }
}

/// Whether `key` names a key the write `operation` changes, so the hub's
/// audit may name it.
pub(crate) fn writes_key(operation: &str, key: &str) -> bool {
    match operation {
        settings::WRITE_OPERATION => SettingKey::find(key).is_some(),
        limits::WRITE_OPERATION => link_limits::KEYS.contains(&key),
        provider_accounts::WRITE_OPERATION => provider_accounts::WRITE_FIELDS.contains(&key),
        mcp::WRITE_OPERATION => mcp::WRITE_FIELDS.contains(&key),
        env::WRITE_OPERATION | env::REVEAL_OPERATION => env::is_audited_name(key),
        library::WRITE_OPERATION => library::is_audited_name(key),
        _ => false,
    }
}

async fn capabilities() -> Json<Capabilities> {
    Json(Capabilities {
        version: CAPABILITIES_VERSION,
        operations: OPERATIONS.map(str::to_owned).to_vec(),
    })
}

/// Runs `request` for the hub's command line and devices on its own node,
/// and across a link only for the hub that manages this node, acting for
/// someone, with the [`ManageGuard`] that let it in.
async fn managed_only(
    managers: Option<Managers>,
    principal: Principal,
    mut request: Request,
    next: Next,
) -> Response {
    let guard = match (principal, managers) {
        (Principal::Cli | Principal::Device(_), None) => Ok(ManageGuard::Own),
        (Principal::Hub(caller), Some(managers)) if caller.on_behalf_of.is_some() => {
            task::spawn_blocking(move || match managers.enrollment(&caller.hub) {
                Ok(Some(enrollment)) => Ok(ManageGuard::Hub {
                    managers,
                    hub: caller.hub,
                    enrollment,
                }),
                Ok(None) => Err(ManageRefusal::NotManaging),
                Err(error) => Err(ManageRefusal::Unconfirmed(error)),
            })
            .await
            .unwrap_or(Err(ManageRefusal::NotManaging))
        }
        _ => Err(ManageRefusal::NotManaging),
    };
    match guard {
        Ok(guard) => {
            request.extensions_mut().insert(guard);
            next.run(request).await
        }
        Err(refusal) => refusal.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_link::{AddressKind, HubPin, HubTrust, Management, NodeIdentity, TrustState};
    use http::{Method, StatusCode};
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        CAPABILITIES_PATH, CAPABILITIES_VERSION, Capabilities, Enrollments, KIND_FIELD,
        ManageGuard, ManageRefusal, operation,
    };
    use crate::node::SELF_FRAME_PREFIX;
    use crate::test_server::{TestServer, private_dir, self_path};

    const OPERATIONS: [&str; 35] = [
        "provider_accounts.read",
        "provider_accounts.refresh",
        "provider_accounts.write",
        "logins.choices",
        "logins.begin",
        "logins.read",
        "logins.finish",
        "logins.cancel",
        "settings.read",
        "settings.write",
        "limits.read",
        "limits.write",
        "models.read",
        "models.write",
        "models.test",
        "models.available",
        "image_models.read",
        "image_models.write",
        "mcp.read",
        "mcp.write",
        "mcp.auth",
        "usage.read",
        "usage.write",
        "speed.read",
        "speed.reset",
        "efficiency.read",
        "env.read",
        "env.write",
        "env.reveal",
        "library.read",
        "library.write",
        "memory.read",
        "memory.write",
        "providers.read",
        "providers.write",
    ];
    const MANAGING_HUB: &str = "managing";
    const OTHER_HUB: &str = "other";
    const HUB_ADDRESS: &str = "https://localhost/link";
    const COMMITTED: &str = "committed";
    const UNKNOWN: &str = "unknown";
    const RETIRED_ACCOUNTS_PATH: &str = "/api/accounts";
    const NOT_PERMITTED_KIND: &str = "not_permitted";

    #[test_case(true ; "device")]
    #[test_case(false ; "command_line")]
    fn the_hubs_own_node_names_its_management_operations(device: bool) {
        let server = TestServer::start();
        let credential = if device {
            server.device_token()
        } else {
            server.server.secret().expose().to_owned()
        };

        let reply = server.send(Method::GET, &self_path(CAPABILITIES_PATH), |request| {
            request.bearer_auth(&credential)
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let capabilities: Capabilities = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            capabilities,
            Capabilities {
                version: CAPABILITIES_VERSION,
                operations: OPERATIONS.map(str::to_owned).to_vec(),
            }
        );
    }

    #[test]
    fn a_frame_capability_never_reaches_management() {
        let server = TestServer::start();

        let reply = server.send(
            Method::GET,
            &format!("{SELF_FRAME_PREFIX}{CAPABILITIES_PATH}"),
            |request| request,
        );

        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
        let refused: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(refused[KIND_FIELD], NOT_PERMITTED_KIND);
    }

    #[test_case(Method::GET, "manage/capabilities", "capabilities.read" ; "capabilities")]
    #[test_case(Method::GET, "manage/usage", "usage.read" ; "usage")]
    #[test_case(Method::GET, "manage/usage/sessions", "usage.read" ; "usage_sessions")]
    #[test_case(Method::GET, "manage/usage/sessions/abc", "usage.read" ; "usage_session")]
    #[test_case(Method::POST, "manage/usage/merge", "usage.write" ; "usage_merge")]
    #[test_case(Method::GET, "manage/usage/merge/targets", "usage.read" ; "usage_merge_targets")]
    #[test_case(Method::GET, "manage/speed", "speed.read" ; "speed")]
    #[test_case(Method::DELETE, "manage/speed", "speed.reset" ; "speed_reset_all")]
    #[test_case(Method::DELETE, "manage/speed/endpoints/7", "speed.reset" ; "speed_reset_endpoint")]
    #[test_case(Method::GET, "manage/speed/endpoints/7", "speed.read" ; "speed_endpoint_read")]
    #[test_case(Method::GET, "manage/efficiency", "efficiency.read" ; "efficiency")]
    #[test_case(Method::GET, "/manage/provider-accounts", "provider_accounts.read" ; "provider_accounts")]
    #[test_case(Method::POST, "manage/provider-accounts/refresh", "provider_accounts.refresh" ; "refresh")]
    #[test_case(Method::PATCH, "manage/provider-accounts/anthropic", "provider_accounts.write" ; "provider_accounts_change")]
    #[test_case(Method::PUT, "manage/provider-accounts/switching", "provider_accounts.write" ; "provider_accounts_across")]
    #[test_case(Method::POST, "manage/provider-accounts/anthropic/work/rename", "provider_accounts.write" ; "provider_account_rename")]
    #[test_case(Method::PATCH, "manage/provider-accounts/anthropic/work/rename", UNKNOWN ; "provider_account_rename_by_the_wrong_method")]
    #[test_case(Method::PATCH, "manage/provider-accounts/refresh/x", UNKNOWN ; "provider_accounts_change_too_deep")]
    #[test_case(Method::POST, "manage/providers/ninfer-4090/rename", "providers.write" ; "provider_rename")]
    #[test_case(Method::PATCH, "manage/settings", "settings.write" ; "settings_write")]
    #[test_case(Method::GET, "manage/settings/schema", "settings.read" ; "settings_schema")]
    #[test_case(Method::PATCH, "manage/limits", "limits.write" ; "limits_write")]
    #[test_case(Method::POST, "manage/logins/abc/finish", "logins.finish" ; "login_finish")]
    #[test_case(Method::DELETE, "manage/logins/abc", "logins.cancel" ; "login_cancel")]
    #[test_case(Method::GET, "manage/logins/choices", "logins.choices" ; "login_choices")]
    #[test_case(Method::GET, "manage/logins/abc", "logins.read" ; "login_read")]
    #[test_case(Method::GET, "manage/models", "models.read" ; "models_read")]
    #[test_case(Method::PUT, "manage/models/decisions", "models.write" ; "models_activate")]
    #[test_case(Method::PUT, "manage/models/embeddings/local", "models.write" ; "models_save")]
    #[test_case(Method::DELETE, "manage/models/embeddings/local", "models.write" ; "models_remove")]
    #[test_case(Method::POST, "manage/models/decisions/typesafe/test", "models.test" ; "models_test")]
    #[test_case(Method::POST, "manage/models/decisions/typesafe/available", "models.available" ; "models_available")]
    #[test_case(Method::GET, "manage/image-models", "image_models.read" ; "image_models_read")]
    #[test_case(Method::PUT, "manage/image-models", "image_models.write" ; "image_models_pick")]
    #[test_case(Method::POST, "manage/image-models/available", "image_models.read" ; "image_models_available")]
    #[test_case(Method::GET, "manage/mcp", "mcp.read" ; "mcp_read")]
    #[test_case(Method::PUT, "manage/mcp/docs", "mcp.write" ; "mcp_save")]
    #[test_case(Method::PATCH, "manage/mcp/docs", "mcp.write" ; "mcp_toggle")]
    #[test_case(Method::DELETE, "manage/mcp/docs", "mcp.write" ; "mcp_remove")]
    #[test_case(Method::POST, "manage/mcp/docs/reconnect", "mcp.write" ; "mcp_reconnect")]
    #[test_case(Method::POST, "manage/mcp/docs/auth", "mcp.auth" ; "mcp_sign_in")]
    #[test_case(Method::DELETE, "manage/mcp/docs/auth", "mcp.auth" ; "mcp_sign_out")]
    #[test_case(Method::POST, "manage/mcp/docs/auth/abc/finish", "mcp.auth" ; "mcp_sign_in_finish")]
    #[test_case(Method::GET, "manage/env", "env.read" ; "env_read")]
    #[test_case(Method::PATCH, "manage/env", "env.write" ; "env_edit")]
    #[test_case(Method::POST, "manage/env/reveal", "env.reveal" ; "env_reveal")]
    #[test_case(Method::POST, "manage/env/secrets", "env.write" ; "env_secret_save")]
    #[test_case(Method::DELETE, "manage/env/secrets", "env.write" ; "env_secret_delete")]
    #[test_case(Method::POST, "manage/env/secrets/move", "env.write" ; "env_secret_move")]
    #[test_case(Method::POST, "manage/env/secrets/renew", "env.write" ; "env_secret_renew")]
    #[test_case(Method::GET, "manage/library", "library.read" ; "library_list")]
    #[test_case(Method::GET, "manage/library/skills/review", "library.read" ; "library_read")]
    #[test_case(Method::PUT, "manage/library/profiles/review", "library.write" ; "library_save")]
    #[test_case(Method::DELETE, "manage/library/commands/review", "library.write" ; "library_delete")]
    #[test_case(Method::GET, "manage/memory/collections", "memory.read" ; "memory_list")]
    #[test_case(Method::GET, "manage/memory/collections/team", "memory.read" ; "memory_read")]
    #[test_case(Method::PATCH, "manage/memory/collections/team", "memory.write" ; "memory_describe")]
    #[test_case(Method::GET, "manage/memory/collections/team/notes/release.md", "memory.read" ; "memory_note_read")]
    #[test_case(Method::PUT, "manage/memory/collections/team/notes/release.md", "memory.write" ; "memory_note_write")]
    #[test_case(Method::DELETE, "manage/memory/collections/team/notes/release.md", "memory.write" ; "memory_note_delete")]
    #[test_case(Method::POST, "manage/memory/bulk", "memory.write" ; "memory_bulk")]
    #[test_case(Method::DELETE, "manage/memory/collections/team", UNKNOWN ; "memory_collection_delete_is_the_hubs")]
    #[test_case(Method::GET, "manage/providers", "providers.read" ; "providers_list")]
    #[test_case(Method::GET, "manage/provider-schema", "providers.read" ; "providers_schema")]
    #[test_case(Method::PUT, "manage/providers/schema", "providers.write" ; "a_provider_named_schema")]
    #[test_case(Method::GET, "manage/providers/schema", UNKNOWN ; "a_provider_read_alone")]
    #[test_case(Method::PUT, "manage/providers/ninfer", "providers.write" ; "providers_save")]
    #[test_case(Method::PUT, "manage/providers/ninfer/toml", "providers.write" ; "providers_save_text")]
    #[test_case(Method::DELETE, "manage/providers/ninfer", "providers.write" ; "providers_delete")]
    #[test_case(Method::DELETE, "manage/providers/ninfer/toml", UNKNOWN ; "providers_text_by_the_wrong_method")]
    #[test_case(Method::PUT, "manage/library/skills", UNKNOWN ; "library_save_without_a_name")]
    #[test_case(Method::GET, "manage/env/reveal", UNKNOWN ; "env_reveal_by_the_wrong_method")]
    #[test_case(Method::POST, "manage/logins//finish", UNKNOWN ; "an_empty_login_id")]
    #[test_case(Method::GET, "manage/provider-accounts/refresh", UNKNOWN ; "refresh_by_the_wrong_method")]
    #[test_case(Method::GET, "manage/sk-ant-api03-secret", UNKNOWN ; "a_path_no_route_answers")]
    fn the_audit_names_only_known_operations(method: Method, path: &str, expected: &str) {
        assert_eq!(operation(&method, path), expected);
    }

    fn hub(id: &str) -> HubPin {
        HubPin {
            id: id.to_owned(),
            url: HUB_ADDRESS.to_owned(),
            url_kind: AddressKind::Direct,
            addresses: Vec::new(),
            label: id.to_owned(),
            identity: NodeIdentity::generate().unwrap().public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            removed_at: None,
            management: Management::Managing,
        }
    }

    /// A guard let in for a hub that has since handed management to
    /// another, with the pins that say so.
    pub(super) fn handed_over_guard() -> (TempDir, ManageGuard) {
        let (directory, trust, guard) = guarded(&hub(MANAGING_HUB), &hub(OTHER_HUB));
        trust
            .set_management(OTHER_HUB, Management::Managing)
            .unwrap();
        (directory, guard)
    }

    /// A guard let in for `managing`, of pins that also pair `other`.
    fn guarded(managing: &HubPin, other: &HubPin) -> (TempDir, Arc<HubTrust>, ManageGuard) {
        let directory = private_dir();
        let trust = Arc::new(HubTrust::open(&directory.path().canonicalize().unwrap()).unwrap());
        trust.pair(managing).unwrap();
        trust.pair(other).unwrap();
        let hub = managing.identity.node_id().to_string();
        let enrollment = Enrollments::enrollment(trust.as_ref(), &hub)
            .unwrap()
            .unwrap();
        let guard = ManageGuard::Hub {
            managers: Arc::clone(&trust) as _,
            hub,
            enrollment,
        };
        (directory, trust, guard)
    }

    #[test]
    fn a_change_commits_while_its_hub_manages() {
        let (_directory, _trust, guard) = guarded(&hub(MANAGING_HUB), &hub(OTHER_HUB));

        assert_eq!(guard.commit(|| COMMITTED).unwrap(), COMMITTED);
    }

    #[test]
    fn a_change_never_commits_after_a_hand_over() {
        let (_directory, trust, guard) = guarded(&hub(MANAGING_HUB), &hub(OTHER_HUB));
        trust
            .set_management(OTHER_HUB, Management::Managing)
            .unwrap();
        let mut ran = false;

        let refused = guard.commit(|| ran = true);

        assert!(matches!(refused, Err(ManageRefusal::NotManaging)));
        assert!(!ran);
    }

    #[test]
    fn the_hub_serves_provider_accounts_only_under_a_node() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::GET, RETIRED_ACCOUNTS_PATH, |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    }
}
