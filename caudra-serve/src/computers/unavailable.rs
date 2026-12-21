//! What a server that runs no computers answers on their routes, so a page tells it apart from
//! a missing computer.

use serde::Serialize;

pub(crate) const COMPUTERS_PATH: &str = "/computers";
/// The desktop ticket route of a computer, which a hub on any system mints for a linked node.
pub(crate) const DESKTOP_TICKET_PATH: &str = "/computers/{name}/desktop/ticket";
pub(crate) const UNAVAILABLE_MESSAGE: &str = "this server runs no computers";
pub(crate) const REASON_UNAVAILABLE: &str = "unavailable";

#[derive(Serialize)]
pub(crate) struct ErrorReply {
    pub(crate) error: String,
    pub(crate) reason: &'static str,
}

#[cfg(not(caudra_computers))]
pub(crate) mod reach {
    use std::sync::Arc;

    use caudra_agent::tools::native::computer::wire::{AgentCall, AgentReply};
    use caudra_agent::tools::native::computer::{Answer, ComputerReach};
    use caudra_storage::StateDir;

    const UNSUPPORTED: &str = "computer is unavailable: hosting computers requires Linux with KVM or a native Apple Silicon build on macOS 14 or later";

    struct Unavailable;

    impl ComputerReach for Unavailable {
        fn call(&self, _: AgentCall) -> Answer {
            Box::pin(async { AgentReply::Error(UNSUPPORTED.to_owned()) })
        }

        fn unavailable(&self) -> Option<String> {
            Some(UNSUPPORTED.to_owned())
        }
    }

    pub fn computer_reach(_: StateDir) -> Arc<dyn ComputerReach> {
        Arc::new(Unavailable)
    }
}

#[cfg(any(test, not(caudra_computers)))]
pub(crate) use answer::routes;

#[cfg(any(test, not(caudra_computers)))]
mod answer {
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use axum::{Json, Router};
    use http::StatusCode;

    use super::{COMPUTERS_PATH, ErrorReply, REASON_UNAVAILABLE, UNAVAILABLE_MESSAGE};

    const EVERY_COMPUTER_PATH: &str = "/computers/{*rest}";

    pub(crate) fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
        Router::new()
            .route(COMPUTERS_PATH, any(unavailable))
            .route(EVERY_COMPUTER_PATH, any(unavailable))
    }

    async fn unavailable() -> Response {
        let reply = ErrorReply {
            error: UNAVAILABLE_MESSAGE.to_owned(),
            reason: REASON_UNAVAILABLE,
        };
        (StatusCode::NOT_FOUND, Json(reply)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use http::{Method, StatusCode};
    use reqwest::Client;
    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::net::TcpListener;

    use super::*;

    const LOOPBACK: &str = "127.0.0.1:0";

    #[test_case(Method::GET, COMPUTERS_PATH; "the_list")]
    #[test_case(Method::POST, COMPUTERS_PATH; "a_create")]
    #[test_case(Method::GET, "/computers/runtime"; "the_runtime")]
    #[test_case(Method::POST, "/computers/dev/terminals"; "a_terminal")]
    #[tokio::test]
    async fn every_computer_route_answers_unavailable(method: Method, path: &str) {
        let listener = TcpListener::bind(LOOPBACK).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, routes::<()>()).await });

        let reply = Client::new()
            .request(method, format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap();

        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            reply.json::<Value>().await.unwrap(),
            json!({ "error": UNAVAILABLE_MESSAGE, "reason": REASON_UNAVAILABLE })
        );
    }
}
