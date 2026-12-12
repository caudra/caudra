//! Restarting the server in place: once it stopped, the process starts the
//! binary it started from again, which a newer build may have replaced.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use tokio_util::sync::CancellationToken;

use crate::StopCause;
use crate::routes::AppState;

pub(crate) const RESTART_PATH: &str = "/api/restart";
pub(crate) const CANNOT_RESTART: &str =
    "This process cannot restart itself. Stop it and start it again.";
pub(crate) const ALREADY_STOPPING: &str = "Already stopping.";
const API_SOURCE: &str = "api";

/// Why the binary a restart would start does not run, `Ok` when it does.
pub type BinaryCheck = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// How a server restarts in place once it stopped.
#[derive(Clone)]
pub struct Restarts {
    /// Runs before the server stops for a restart, which it refuses when
    /// the binary does not run, so the server keeps serving instead.
    pub check: BinaryCheck,
}

/// Checks the binary, then stops the server for a restart in place, or
/// says why it keeps serving instead. Blocks while the check runs.
pub(crate) fn restart_in_place(
    restarts: Option<&Restarts>,
    stop: &CancellationToken,
    cause: &StopCause,
    source: &str,
) -> Result<(), String> {
    let restarts = restarts.ok_or(CANNOT_RESTART)?;
    if stop.is_cancelled() {
        return Err(ALREADY_STOPPING.to_owned());
    }
    (restarts.check)().inspect_err(|reason| {
        tracing::warn!(%reason, source, "refused a restart, as the binary does not run");
    })?;
    if !cause.restart() {
        return Err(ALREADY_STOPPING.to_owned());
    }
    tracing::info!(source, "restart requested");
    stop.cancel();
    Ok(())
}

/// [`restart_in_place`], answering `202 Accepted` before the server winds
/// down.
pub(crate) async fn restart(State(state): State<Arc<AppState>>) -> Response {
    accepted(move || {
        restart_in_place(
            state.restarts.as_ref(),
            &state.stop,
            &state.cause,
            API_SOURCE,
        )
    })
    .await
}

/// Runs `restarting` off the runtime, answering `202 Accepted` once it
/// stopped the process for a restart, else `409 Conflict` with why not.
pub(crate) async fn accepted(
    restarting: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(restarting).await {
        Ok(Ok(())) => StatusCode::ACCEPTED.into_response(),
        Ok(Err(reason)) => (StatusCode::CONFLICT, reason).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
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
