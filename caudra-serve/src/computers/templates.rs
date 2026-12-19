use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use caudra_computer::registry::{TEMPLATE_PROTOCOL, TemplateAction, TemplateResult};
use serde_json::{Value, json};

use super::{ComputerRefusal, ComputerService, ComputerView, launches, service, versioned};
use crate::node::NodeState;

pub(crate) const PATH: &str = "/computers/_templates";
const WRONG_PROTOCOL: &str = "this machine needs a matching version of Caudra to manage templates";

pub(super) async fn list(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Value>, ComputerRefusal> {
    Ok(Json(run(service(&state)?, TemplateAction::List).await?))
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
    let action = versioned(body, TEMPLATE_PROTOCOL, WRONG_PROTOCOL)?;
    run(service, action).await
}

async fn run(
    service: &Arc<ComputerService>,
    action: TemplateAction,
) -> Result<Value, ComputerRefusal> {
    let result = if matches!(action, TemplateAction::List) {
        match service.computers().await {
            Ok(computers) if computers.supports_templates() => {
                computers.template_action(action).await?
            }
            Ok(_) | Err(ComputerRefusal::RuntimeMissing) => {
                return Ok(
                    json!({"protocol": TEMPLATE_PROTOCOL, "supported": false, "templates": []}),
                );
            }
            Err(error) => return Err(error),
        }
    } else {
        service
            .mutate(move |computers| async move { Ok(computers.template_action(action).await?) })
            .await?
    };
    Ok(match result {
        TemplateResult::List(templates) => {
            json!({"protocol": TEMPLATE_PROTOCOL, "supported": true, "launches": launches::PROTOCOL, "templates": templates})
        }
        TemplateResult::Computer(computer) => {
            json!({"computer": ComputerView::from(computer.as_ref())})
        }
        TemplateResult::System(system) => json!({"system": system}),
        TemplateResult::Version(version) => json!({"version": version}),
        TemplateResult::Revision(revision) => json!({"revision": revision}),
    })
}
