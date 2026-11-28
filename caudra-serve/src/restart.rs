//! Restarting the server in place: once it stopped, the process starts the
//! binary it started from again, which a newer build may have replaced.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use futures_lite::future::Boxed;
use http::StatusCode;

use crate::routes::AppState;

pub(crate) const RESTART_PATH: &str = "/api/restart";
pub(crate) const CANNOT_RESTART: &str =
    "This server cannot restart itself. Stop it and start it again.";
pub(crate) const ALREADY_STOPPING: &str = "The server is already stopping.";

/// Why the binary a restart would start does not run, `Ok` when it does.
pub type BinaryCheck = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;
/// Asks on the server's terminal whether a Ctrl+C restarts it: `true` to
/// restart, `false` to stop.
pub type RestartQuestion = Arc<dyn Fn() -> Boxed<bool> + Send + Sync>;

/// How a server restarts in place once it stopped.
#[derive(Clone)]
pub struct Restarts {
    /// Runs before the server stops for a restart, which it refuses when
    /// the binary does not run, so the server keeps serving instead.
    pub check: BinaryCheck,
    /// `None` without a terminal to ask on, where Ctrl+C only stops.
    pub ask: Option<RestartQuestion>,
}

impl Restarts {
    pub(crate) async fn checked(&self) -> Result<(), String> {
        let check = Arc::clone(&self.check);
        tokio::task::spawn_blocking(move || check())
            .await
            .unwrap_or_else(|error| Err(error.to_string()))
    }
}

/// Checks the binary, then stops the server for a restart in place,
/// answering `202 Accepted` before it winds down.
pub(crate) async fn restart(State(state): State<Arc<AppState>>) -> Response {
    let Some(restarts) = &state.restarts else {
        return (StatusCode::CONFLICT, CANNOT_RESTART).into_response();
    };
    if state.stop.is_cancelled() {
        return (StatusCode::CONFLICT, ALREADY_STOPPING).into_response();
    }
    if let Err(reason) = restarts.checked().await {
        tracing::warn!(%reason, "refused a restart, as the binary does not run");
        return (StatusCode::CONFLICT, reason).into_response();
    }
    if !state.cause.restart() {
        return (StatusCode::CONFLICT, ALREADY_STOPPING).into_response();
    }
    tracing::info!(source = "api", "restart requested");
    state.stop.cancel();
    StatusCode::ACCEPTED.into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use http::{Method, StatusCode};
    use test_case::test_case;

    use super::{CANNOT_RESTART, RESTART_PATH, Restarts};
    use crate::Access;
    use crate::routes::INFO_PATH;
    use crate::test_server::TestServer;

    const BINARY_FAILS: &str = "Not restarting: the binary failed.";

    fn restarting(check: Option<Result<(), &'static str>>) -> Access {
        Access {
            restarts: check.map(|check| Restarts {
                check: Arc::new(move || check.map_err(str::to_owned)),
                ask: None,
            }),
            ..Access::default()
        }
    }

    #[test]
    fn a_signed_in_browser_restarts_the_server_once_its_binary_runs() {
        let server = TestServer::start_with_access(restarting(Some(Ok(()))));
        let token = server.device_token();

        let reply = server.send(Method::POST, RESTART_PATH, |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        assert!(server.server.stop_cause().restarts());
    }

    #[test_case(Some(Err(BINARY_FAILS)), BINARY_FAILS ; "binary_fails")]
    #[test_case(None, CANNOT_RESTART ; "server_cannot_restart")]
    fn a_refused_restart_keeps_the_server_serving(
        check: Option<Result<(), &'static str>>,
        refusal: &str,
    ) {
        let server = TestServer::start_with_access(restarting(check));
        let token = server.device_token();

        let reply = server.send(Method::POST, RESTART_PATH, |request| {
            request.bearer_auth(&token)
        });
        let info = server.send(Method::GET, INFO_PATH, |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(
            (reply.status, reply.body.as_str()),
            (StatusCode::CONFLICT, refusal)
        );
        assert_eq!(info.status, StatusCode::OK);
        assert!(!server.server.stop_cause().restarts());
    }
}
