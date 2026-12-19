use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use caudra_computer::registry::{FIREWALL_PROTOCOL, FirewallAction};
use serde_json::Value;

use super::{ComputerRefusal, ComputerService, service, versioned};
use crate::node::NodeState;

pub(crate) const PATH: &str = "/computers/_firewalls";
const WRONG_PROTOCOL: &str = "Update Caudra on both machines to change the firewall.";

pub(super) async fn list(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Value>, ComputerRefusal> {
    Ok(Json(
        service(&state)?
            .computers()
            .await?
            .firewall_action(FirewallAction::List)
            .await?,
    ))
}

pub(super) async fn apply(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, ComputerRefusal> {
    let Json(body) = body?;
    Ok(Json(request(service(&state)?, body).await?))
}

pub(super) async fn request(
    service: &Arc<ComputerService>,
    body: Value,
) -> Result<Value, ComputerRefusal> {
    let action = versioned(body, FIREWALL_PROTOCOL, WRONG_PROTOCOL)?;
    match action {
        FirewallAction::List | FirewallAction::Check { .. } | FirewallAction::Review { .. } => {
            Ok(service.computers().await?.firewall_action(action).await?)
        }
        _ => {
            service
                .mutate(
                    move |computers| async move { Ok(computers.firewall_action(action).await?) },
                )
                .await
        }
    }
}
