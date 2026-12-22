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
    Ok(Json(request(service(&state), body).await?))
}

/// Reviews and checks need no `service`, so a machine without computers answers them too.
pub(super) async fn request(
    service: Result<&Arc<ComputerService>, ComputerRefusal>,
    body: Value,
) -> Result<Value, ComputerRefusal> {
    let action: FirewallAction = versioned(body, FIREWALL_PROTOCOL, WRONG_PROTOCOL)?;
    if let Some(answer) = action.answer_without_runtime() {
        return Ok(answer?);
    }
    let service = service?;
    match action {
        FirewallAction::List => Ok(service.computers().await?.firewall_action(action).await?),
        _ => {
            service
                .mutate(
                    move |computers| async move { Ok(computers.firewall_action(action).await?) },
                )
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_computer::firewall::{Decision, Reason, Review, WarningKind};
    use caudra_computer::registry::RegistryError;
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const HOST: &str = "example.org";
    const HTTPS: u16 = 443;
    const URL: &str = "https://example.org";

    fn restricted(rules: Value) -> Value {
        json!({"version":1, "mode":"restricted", "rules":rules})
    }

    async fn without_computers(mut body: Value) -> Result<Value, ComputerRefusal> {
        body["protocol"] = FIREWALL_PROTOCOL.into();
        request(Err(ComputerRefusal::Unavailable), body).await
    }

    #[tokio::test]
    async fn review_normalizes_rules_without_computers() {
        let rule = json!({"destination":HOST, "protocol":"tcp", "port":HTTPS});
        let policy = restricted(json!([rule, rule]));

        let answer = without_computers(json!({"action":"review", "policy":policy}))
            .await
            .unwrap();

        let review: Review = serde_json::from_value(answer).unwrap();
        assert_eq!(review.policy.rules.len(), 1);
        assert_eq!(review.warnings[0].kind, WarningKind::Duplicate);
    }

    #[tokio::test]
    async fn check_decides_without_computers() {
        let policy = restricted(json!([{"destination":HOST, "protocol":"tcp", "port":HTTPS}]));

        let answer = without_computers(json!({
            "action":"check", "policy":policy, "destination":HOST, "protocol_name":"tcp",
            "port":HTTPS
        }))
        .await
        .unwrap();

        let decision: Decision = serde_json::from_value(answer).unwrap();
        assert!(decision.allowed);
        assert_eq!(decision.reason, Reason::Rule);
    }

    #[tokio::test]
    async fn review_refuses_an_invalid_rule_without_computers() {
        let policy = restricted(json!([{"destination":URL, "protocol":"tcp", "port":HTTPS}]));

        let refusal = without_computers(json!({"action":"review", "policy":policy}))
            .await
            .unwrap_err();

        assert!(matches!(
            refusal,
            ComputerRefusal::Registry(RegistryError::Invalid(_))
        ));
    }

    #[test_case(json!({"action":"list"}); "list")]
    #[test_case(json!({"action":"create_profile", "name":HOST, "policy":restricted(json!([]))}); "create_profile")]
    #[tokio::test]
    async fn actions_on_computers_need_them(body: Value) {
        let refusal = without_computers(body).await.unwrap_err();

        assert!(matches!(refusal, ComputerRefusal::Unavailable));
    }
}
