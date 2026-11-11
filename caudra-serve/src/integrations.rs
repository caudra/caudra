//! The services the web UI is connected to, such as a code host's pull
//! requests. Calls run here, on the server the browser signed in to, so the
//! browser never talks to a service and no credential ever leaves this
//! process except toward the API of the host its connection names. Every
//! refusal answers `{error, reason, retry_at}`.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use caudra_integrations::change_requests::ChangeRequests;
use caudra_integrations::connection::Connection;
use caudra_integrations::hub::{ConnectionView, NewConnection, Overview};
use caudra_integrations::model::{
    ChangeRequest, ChangeRequestDetail, ChangeRequestRef, ChangedFiles, Check, FileRevisions,
    ListQuery, Page, RepoRef, StateFilter, Thread,
};
use caudra_integrations::{IntegrationError, Reason};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::task::JoinError;

use crate::link::spawn_blocking;
use crate::routes::AppState;

pub(crate) const INTEGRATIONS_PATH: &str = "/api/integrations";
pub(crate) const CONNECTIONS_PATH: &str = "/api/integrations/connections";
pub(crate) const CONNECTION_PATH: &str = "/api/integrations/connections/{id}";
pub(crate) const CONNECTION_PROBE_PATH: &str = "/api/integrations/connections/{id}/probe";
pub(crate) const CHANGE_REQUESTS_PATH: &str = "/api/integrations/change-requests";
pub(crate) const CHANGE_REQUEST_PATH: &str = "/api/integrations/change-requests/{number}";
pub(crate) const CHECKS_PATH: &str = "/api/integrations/change-requests/{number}/checks";
pub(crate) const FILES_PATH: &str = "/api/integrations/change-requests/{number}/files";
pub(crate) const FILE_PATH: &str = "/api/integrations/change-requests/{number}/file";
pub(crate) const THREADS_PATH: &str = "/api/integrations/change-requests/{number}/threads";
const TASK_FAILED: &str = "the integration call stopped before it answered";

/// Why a route did not answer, as the web UI reads it.
#[derive(Debug)]
enum Refusal {
    Integration(IntegrationError),
    Task(JoinError),
}

impl From<IntegrationError> for Refusal {
    fn from(error: IntegrationError) -> Self {
        Self::Integration(error)
    }
}

impl From<JoinError> for Refusal {
    fn from(error: JoinError) -> Self {
        Self::Task(error)
    }
}

impl Refusal {
    fn invalid(rejection: impl ToString) -> Self {
        Self::Integration(IntegrationError::Invalid(rejection.to_string()))
    }
}

#[derive(Serialize)]
struct ErrorReply {
    error: String,
    reason: Reason,
    retry_at: Option<Timestamp>,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let error = match self {
            Self::Integration(error) => error,
            Self::Task(error) => {
                tracing::error!(%error, "integration task failed");
                let reply = ErrorReply {
                    error: TASK_FAILED.to_owned(),
                    reason: Reason::Failed,
                    retry_at: None,
                };
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(reply)).into_response();
            }
        };
        let status = match error.reason() {
            Reason::NotConnected | Reason::NotFound => StatusCode::NOT_FOUND,
            Reason::Unauthorized | Reason::Forbidden => StatusCode::FORBIDDEN,
            Reason::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Reason::Unreachable => StatusCode::BAD_GATEWAY,
            Reason::Unsupported | Reason::Failed => StatusCode::UNPROCESSABLE_ENTITY,
            Reason::Invalid => StatusCode::BAD_REQUEST,
            Reason::Conflict => StatusCode::CONFLICT,
        };
        tracing::debug!(reason = ?error.reason(), %error, "integration call refused");
        let reply = ErrorReply {
            error: error.to_string(),
            reason: error.reason(),
            retry_at: error.retry_at(),
        };
        (status, Json(reply)).into_response()
    }
}

#[derive(Serialize)]
struct Items<T> {
    items: Vec<T>,
}

#[derive(Deserialize)]
struct RepoQuery {
    host: String,
    repo: String,
}

#[derive(Deserialize)]
struct ListParams {
    host: String,
    repo: String,
    #[serde(default)]
    state: StateFilter,
    branch: Option<String>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct FileQuery {
    host: String,
    repo: String,
    path: String,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(INTEGRATIONS_PATH, get(overview))
        .route(CONNECTIONS_PATH, post(connect))
        .route(CONNECTION_PATH, delete(disconnect))
        .route(CONNECTION_PROBE_PATH, post(probe))
        .route(CHANGE_REQUESTS_PATH, get(list))
        .route(CHANGE_REQUEST_PATH, get(detail))
        .route(CHECKS_PATH, get(checks))
        .route(FILES_PATH, get(files))
        .route(FILE_PATH, get(file))
        .route(THREADS_PATH, get(threads))
}

/// `GET /api/integrations`: what can be connected, and what is.
async fn overview(State(state): State<Arc<AppState>>) -> Json<Overview> {
    Json(state.integrations.overview())
}

/// `POST /api/integrations/connections`: probes the credential, then saves
/// the connection in place of any to the same service and host.
async fn connect(
    State(state): State<Arc<AppState>>,
    body: Result<Json<NewConnection>, JsonRejection>,
) -> Result<(StatusCode, Json<ConnectionView>), Refusal> {
    let Json(new) = body.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let hub = Arc::clone(&state.integrations);
    let view = spawn_blocking(move || hub.connect(new)).await??;
    Ok((StatusCode::CREATED, Json(view)))
}

/// `DELETE /api/integrations/connections/{id}`: forgets the connection and
/// deletes its credential.
async fn disconnect(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, Refusal> {
    let hub = Arc::clone(&state.integrations);
    spawn_blocking(move || hub.disconnect(&id)).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/integrations/connections/{id}/probe`: checks the credential
/// again and answers the connection with its status.
async fn probe(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<ConnectionView>, Refusal> {
    let hub = Arc::clone(&state.integrations);
    Ok(Json(spawn_blocking(move || hub.probe(&id)).await??))
}

/// `GET /api/integrations/change-requests?host&repo&state&branch&cursor`.
async fn list(
    State(state): State<Arc<AppState>>,
    query: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Page<ChangeRequest>>, Refusal> {
    let Query(params) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = RepoRef::parse(&params.repo)?;
    let query = ListQuery {
        state: params.state,
        branch: params.branch,
        cursor: params.cursor,
    };
    on_change_requests(&state, params.host, move |service, connection| {
        service.list(connection, &repo, &query)
    })
    .await
    .map(Json)
}

/// `GET /api/integrations/change-requests/{number}?host&repo`.
async fn detail(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<ChangeRequestDetail>, Refusal> {
    let (host, change) = addressed(number, query)?;
    on_change_requests(&state, host, move |service, connection| {
        service.get(connection, &change)
    })
    .await
    .map(Json)
}

/// `GET .../{number}/checks?host&repo`.
async fn checks(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<Items<Check>>, Refusal> {
    let (host, change) = addressed(number, query)?;
    on_change_requests(&state, host, move |service, connection| {
        service.checks(connection, &change)
    })
    .await
    .map(|items| Json(Items { items }))
}

/// `GET .../{number}/files?host&repo`.
async fn files(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<ChangedFiles>, Refusal> {
    let (host, change) = addressed(number, query)?;
    on_change_requests(&state, host, move |service, connection| {
        service.files(connection, &change)
    })
    .await
    .map(Json)
}

/// `GET .../{number}/file?host&repo&path`: both sides of one changed file.
async fn file(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<FileQuery>, QueryRejection>,
) -> Result<Json<FileRevisions>, Refusal> {
    let Path(number) = number.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let change = ChangeRequestRef {
        repo: RepoRef::parse(&query.repo)?,
        number,
    };
    on_change_requests(&state, query.host, move |service, connection| {
        service.file_revisions(connection, &change, &query.path)
    })
    .await
    .map(Json)
}

/// `GET .../{number}/threads?host&repo`.
async fn threads(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<Items<Thread>>, Refusal> {
    let (host, change) = addressed(number, query)?;
    on_change_requests(&state, host, move |service, connection| {
        service.threads(connection, &change)
    })
    .await
    .map(|items| Json(Items { items }))
}

fn addressed(
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<(String, ChangeRequestRef), Refusal> {
    let Path(number) = number.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let change = ChangeRequestRef {
        repo: RepoRef::parse(&query.repo)?,
        number,
    };
    Ok((query.host, change))
}

/// Runs `call` off the runtime against the connection for exactly `host`.
async fn on_change_requests<T: Send + 'static>(
    state: &AppState,
    host: String,
    call: impl FnOnce(&dyn ChangeRequests, &Connection) -> Result<T, IntegrationError> + Send + 'static,
) -> Result<T, Refusal> {
    let hub = Arc::clone(&state.integrations);
    Ok(spawn_blocking(move || hub.with_change_requests(&host, call)).await??)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::sync::{Arc, Mutex};

    use caudra_integrations::transport::{Request, Response, Transport, TransportError};
    use caudra_storage::integrations::{connections_path, credential_path};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{CHANGE_REQUESTS_PATH, CONNECTIONS_PATH, INTEGRATIONS_PATH};
    use crate::test_server::{Reply, TestServer};

    const TOKEN: &str = "ghp_canary4711";
    const OTHER_TOKEN: &str = "ghp_canary0815";
    const INTEGRATION: &str = "github";
    const HOST: &str = "github.com";
    const REPO: &str = "octo/hello";
    const USER_URL: &str = "https://api.github.com/user";
    const GRAPHQL_URL: &str = "https://api.github.com/graphql";
    const LOGIN: &str = "octo";
    const RETRY_AFTER: &str = "retry-after";
    const RETRY_SECONDS: &str = "60";
    const OK: u16 = 200;
    const UNAUTHORIZED: u16 = 401;
    const TOO_MANY_REQUESTS: u16 = 429;
    const NOT_FOUND: u16 = 404;

    #[derive(Default)]
    struct Recorder {
        replies: Mutex<HashMap<&'static str, Response>>,
        sent: Mutex<Vec<String>>,
    }

    impl Recorder {
        fn reply(&self, url: &'static str, status: u16, headers: &[(&str, &str)], body: &Value) {
            let response = Response {
                status,
                headers: headers
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
                body: body.to_string().into_bytes(),
            };
            self.replies.lock().unwrap().insert(url, response);
        }

        fn sent(&self) -> Vec<String> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl Transport for Recorder {
        fn send(&self, request: &Request) -> Result<Response, TransportError> {
            let url = request.url.to_string();
            self.sent.lock().unwrap().push(url.clone());
            Ok(self
                .replies
                .lock()
                .unwrap()
                .get(url.as_str())
                .cloned()
                .unwrap_or(Response {
                    status: NOT_FOUND,
                    headers: Vec::new(),
                    body: Vec::new(),
                }))
        }
    }

    fn start() -> (TestServer, Arc<Recorder>, String) {
        let recorder = Arc::new(Recorder::default());
        recorder.reply(
            USER_URL,
            OK,
            &[],
            &json!({ "login": LOGIN, "name": null, "html_url": null }),
        );
        let server =
            TestServer::start_with_integrations(Arc::clone(&recorder) as Arc<dyn Transport>);
        let token = server.device_token();
        (server, recorder, token)
    }

    fn send(
        server: &TestServer,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Reply {
        server.send(method, path, |request| {
            let request = request.bearer_auth(token);
            match body {
                Some(body) => request.json(&body),
                None => request,
            }
        })
    }

    fn connect(server: &TestServer, token: &str, secret: &str) -> Reply {
        send(
            server,
            token,
            Method::POST,
            CONNECTIONS_PATH,
            Some(json!({
                "integration": INTEGRATION, "host": HOST, "source": "token",
                "fields": { "token": secret },
            })),
        )
    }

    fn overview(server: &TestServer, token: &str) -> Value {
        let reply = send(server, token, Method::GET, INTEGRATIONS_PATH, None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn body(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap()
    }

    fn list_path() -> String {
        format!("{CHANGE_REQUESTS_PATH}?host={HOST}&repo={REPO}")
    }

    #[test]
    fn a_connection_is_saved_and_no_reply_holds_its_token() {
        let (server, _recorder, token) = start();

        let made = connect(&server, &token, TOKEN);

        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let listed = overview(&server, &token);
        let saved = fs::read_to_string(connections_path(&server.state_dir)).unwrap();
        for shown in [&made.body, &listed.to_string(), &saved] {
            assert!(!shown.contains(TOKEN), "{shown}");
        }
        assert_eq!(body(&made)["account"]["login"], LOGIN);
        assert_eq!(listed["connections"][0]["status"], "connected");
        assert_eq!(listed["integrations"][0]["id"], INTEGRATION);
        let restarted = server.restart();
        let token = restarted.device_token();
        assert_eq!(
            overview(&restarted, &token)["connections"][0]["status"],
            "unchecked"
        );
    }

    #[test]
    fn a_refused_token_is_not_saved() {
        let (server, recorder, token) = start();
        recorder.reply(
            USER_URL,
            UNAUTHORIZED,
            &[],
            &json!({ "message": "Bad credentials" }),
        );

        let refused = connect(&server, &token, TOKEN);

        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert_eq!(body(&refused)["reason"], "unauthorized");
        assert_eq!(overview(&server, &token)["connections"], json!([]));
    }

    #[test]
    fn a_host_without_a_connection_is_not_connected_and_nothing_is_sent() {
        let (server, recorder, token) = start();

        let refused = send(&server, &token, Method::GET, &list_path(), None);

        assert_eq!(refused.status, StatusCode::NOT_FOUND);
        assert_eq!(
            body(&refused),
            json!({ "error": body(&refused)["error"], "reason": "not_connected", "retry_at": null })
        );
        assert!(recorder.sent().is_empty());
    }

    #[test]
    fn a_second_connection_to_the_host_replaces_the_first() {
        let (server, _recorder, token) = start();
        let first = body(&connect(&server, &token, TOKEN));

        let second = body(&connect(&server, &token, OTHER_TOKEN));

        assert_eq!(first["id"], second["id"]);
        assert_eq!(
            overview(&server, &token)["connections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let id = second["id"].as_str().unwrap();
        let stored = fs::read_to_string(credential_path(&server.state_dir, id).unwrap()).unwrap();
        assert!(stored.contains(OTHER_TOKEN) && !stored.contains(TOKEN));
    }

    #[test]
    fn disconnecting_deletes_the_secret() {
        let (server, _recorder, token) = start();
        let made = body(&connect(&server, &token, TOKEN));
        let id = made["id"].as_str().unwrap();

        let removed = send(
            &server,
            &token,
            Method::DELETE,
            &format!("{CONNECTIONS_PATH}/{id}"),
            None,
        );

        assert_eq!(removed.status, StatusCode::NO_CONTENT);
        assert!(!credential_path(&server.state_dir, id).unwrap().exists());
        assert_eq!(overview(&server, &token)["connections"], json!([]));
    }

    #[test_case(UNAUTHORIZED, &[], StatusCode::FORBIDDEN, "unauthorized", false; "unauthorized")]
    #[test_case(TOO_MANY_REQUESTS, &[(RETRY_AFTER, RETRY_SECONDS)], StatusCode::TOO_MANY_REQUESTS, "rate_limited", true; "rate_limited")]
    fn a_service_refusal_keeps_its_reason(
        upstream: u16,
        headers: &[(&str, &str)],
        status: StatusCode,
        reason: &str,
        retry: bool,
    ) {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);
        recorder.reply(GRAPHQL_URL, upstream, headers, &json!({ "message": "no" }));

        let refused = send(&server, &token, Method::GET, &list_path(), None);

        assert_eq!(refused.status, status, "{}", refused.body);
        let refused = body(&refused);
        assert_eq!(refused["reason"], reason);
        assert_eq!(refused["retry_at"].is_string(), retry);
    }

    #[test_case(&format!("{CHANGE_REQUESTS_PATH}?host={HOST}"); "no_repo")]
    #[test_case(&format!("{CHANGE_REQUESTS_PATH}?host=github.com/evil&repo={REPO}"); "host_with_a_path")]
    #[test_case(&format!("{CHANGE_REQUESTS_PATH}/seven?host={HOST}&repo={REPO}"); "number_not_a_number")]
    fn a_malformed_request_is_invalid(path: &str) {
        let (server, recorder, token) = start();

        let refused = send(&server, &token, Method::GET, path, None);

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "invalid");
        assert!(recorder.sent().is_empty());
    }
}
