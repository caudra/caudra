//! `manage/`: what a node serves the hub that manages it, beside its
//! workloads: which management operations it answers, and its accounts.
//! The hub's own node serves them to the hub's command line and devices.
//! A node across a link serves them only to the hub its pin names its
//! managing hub, acting for someone. Management is not a workload, so
//! pausing and the `[link]` services list leave it open.

pub(crate) mod accounts;

use std::sync::Arc;

use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use http::StatusCode;
use serde::Serialize;
use serde_json::json;
use tokio::task;

use crate::auth::Principal;
use crate::node::NodeState;

pub(crate) const CAPABILITIES_PATH: &str = "/manage/capabilities";
/// Raised whenever an operation's meaning changes. A new operation is only
/// listed.
pub(crate) const CAPABILITIES_VERSION: u32 = 1;
const OPERATIONS: [&str; 2] = [accounts::READ_OPERATION, accounts::REFRESH_OPERATION];
const NOT_MANAGING: &str =
    "This node does not let the hub manage it. On the node, caudra link manage hands it management";
const NOT_MANAGING_KIND: &str = "not_managing";
const ERROR_FIELD: &str = "error";
const KIND_FIELD: &str = "kind";

/// Whether the hub with a key of this fingerprint manages this node. Reads
/// the node's pins, so it blocks.
pub(crate) type Managers = Arc<dyn Fn(&str) -> bool + Send + Sync>;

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
        .merge(accounts::routes())
        .route_layer(middleware::from_fn(
            move |principal: Extension<Principal>, request: Request, next: Next| {
                managed_only(managers.clone(), principal.0, request, next)
            },
        ))
}

async fn capabilities() -> Json<Capabilities> {
    Json(Capabilities {
        version: CAPABILITIES_VERSION,
        operations: OPERATIONS.map(str::to_owned).to_vec(),
    })
}

/// Runs `request` for the hub's command line and devices on its own node,
/// and across a link only for the hub that manages this node, acting for
/// someone.
async fn managed_only(
    managers: Option<Managers>,
    principal: Principal,
    request: Request,
    next: Next,
) -> Response {
    let managing = match (principal, managers) {
        (Principal::Cli | Principal::Device(_), None) => true,
        (Principal::Hub(caller), Some(managers)) if caller.on_behalf_of.is_some() => {
            task::spawn_blocking(move || managers(&caller.hub))
                .await
                .unwrap_or_default()
        }
        _ => false,
    };
    if managing {
        return next.run(request).await;
    }
    (
        StatusCode::FORBIDDEN,
        Json(json!({ ERROR_FIELD: NOT_MANAGING, KIND_FIELD: NOT_MANAGING_KIND })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use http::{Method, StatusCode};
    use serde_json::Value;
    use test_case::test_case;

    use super::{CAPABILITIES_PATH, CAPABILITIES_VERSION, Capabilities, KIND_FIELD};
    use crate::node::SELF_FRAME_PREFIX;
    use crate::test_server::{TestServer, self_path};

    const OPERATIONS: [&str; 2] = ["accounts.read", "accounts.refresh"];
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

    #[test]
    fn the_hub_serves_accounts_only_under_a_node() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::GET, RETIRED_ACCOUNTS_PATH, |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    }
}
