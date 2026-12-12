use std::sync::Arc;

use axum::{Json, extract::State};
use caudra_providers::{model::Model, provider_accounts::require_provider_account};
use http::StatusCode;
use serde::Serialize;
use tokio::task;

use crate::routes::AppState;

pub(crate) const PATH: &str = "/api/setup";
pub type DefaultModel = Arc<dyn Fn() -> Result<Model, String> + Send + Sync>;

#[derive(Serialize)]
pub(crate) struct Setup {
    model: Readiness,
}

#[derive(Serialize)]
struct Readiness {
    ready: bool,
    provider: Option<String>,
    model: Option<String>,
    reason: Option<String>,
}

pub(crate) async fn read(State(state): State<Arc<AppState>>) -> Result<Json<Setup>, StatusCode> {
    let resolve = state
        .default_model
        .clone()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    task::spawn_blocking(move || {
        let model = match resolve() {
            Ok(model) => {
                let reason = require_provider_account(&model.provider)
                    .err()
                    .map(|error| error.user_message());
                Readiness {
                    ready: reason.is_none(),
                    provider: Some(model.provider.to_string()),
                    model: Some(model.id),
                    reason,
                }
            }
            Err(reason) => Readiness {
                ready: false,
                provider: None,
                model: None,
                reason: Some(reason),
            },
        };
        Json(Setup { model })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use caudra_providers::model::Model;
    use http::{Method, StatusCode};
    use serde_json::{Value, json};

    use super::PATH;
    use crate::{
        Access,
        test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, TestServer, in_own_config},
    };

    #[test]
    fn setup_checks_the_current_default_on_each_request() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            in_own_config(
                "setup::tests::setup_checks_the_current_default_on_each_request",
                &[("OPENAI_API_KEY", "")],
            );
            return;
        }
        let local = Arc::new(AtomicBool::new(false));
        let choice = Arc::clone(&local);
        let server = TestServer::start_with_access(Access {
            default_model: Some(Arc::new(move || {
                let spec = if choice.load(Ordering::Relaxed) {
                    "ollama/llama3.2"
                } else {
                    "openai/gpt-4o"
                };
                Model::from_spec(spec).map_err(|error| error.to_string())
            })),
            ..Access::default()
        });
        assert_eq!(
            server.send(Method::GET, PATH, |r| r).status,
            StatusCode::UNAUTHORIZED
        );
        let token = server.device_token();
        let read = || {
            let reply = server.send(Method::GET, PATH, |r| r.bearer_auth(&token));
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            serde_json::from_str::<Value>(&reply.body).unwrap()["model"].clone()
        };
        let missing = read();
        assert_eq!(missing["ready"], false);
        assert_eq!(missing["provider"], "openai");
        assert!(missing["reason"].as_str().is_some_and(|s| !s.is_empty()));
        local.store(true, Ordering::Relaxed);
        assert_eq!(
            read(),
            json!({"ready":true,"provider":"ollama","model":"llama3.2","reason":null})
        );
        println!("{OWN_CONFIG_DONE}");
    }
}
