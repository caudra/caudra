//! The services the web UI is connected to, such as a code host's pull
//! requests. Calls run here, on the server the browser signed in to, so the
//! browser never talks to a service and no credential ever leaves this
//! process except toward the API of the host its connection names. Every
//! refusal answers `{error, reason, retry_at}`.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Extension, Json, Router};
use caudra_integrations::change_requests::{ChangeRequestReview, ChangeRequests};
use caudra_integrations::connection::Connection;
use caudra_integrations::hub::{ConnectionView, NewConnection, Overview};
use caudra_integrations::model::{
    AutoMergeChange, BranchUpdate, ChangeRequest, ChangeRequestDetail, ChangeRequestEdit,
    ChangeRequestRef, ChangeStats, ChangedFiles, Check, CheckoutSource, Comment, ExpectedHead,
    FileRevisions, Issue, IssueDetail, Label, LabelChange, ListQuery, Listing, MergeSubmission,
    NewChangeRequest, NewRepository, Owner, Page, Participant, ReactionChange, Reference, RepoRef,
    Repository, RepositorySummary, Review, ReviewSubmission, ReviewVerdict, ReviewerChange,
    SearchQuery, SearchResult, StateFilter, StatsQuery, TargetState, Thread, ViewedChange,
    ViewedFile,
};
use caudra_integrations::{Hub, IntegrationError, Reason};
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::task::JoinError;

use crate::Tailnet;
use crate::link::spawn_blocking;
use crate::routes::AppState;

pub(crate) const INTEGRATIONS_PATH: &str = "/api/integrations";
pub(crate) const CONNECTIONS_PATH: &str = "/api/integrations/connections";
pub(crate) const CONNECTION_PATH: &str = "/api/integrations/connections/{id}";
pub(crate) const CONNECTION_PROBE_PATH: &str = "/api/integrations/connections/{id}/probe";
pub(crate) const REPOSITORY_PATH: &str = "/api/integrations/repository";
pub(crate) const CHANGE_REQUESTS_PATH: &str = "/api/integrations/change-requests";
pub(crate) const CHANGE_REQUEST_PATH: &str = "/api/integrations/change-requests/{number}";
pub(crate) const CHECKS_PATH: &str = "/api/integrations/change-requests/{number}/checks";
pub(crate) const FILES_PATH: &str = "/api/integrations/change-requests/{number}/files";
pub(crate) const FILE_PATH: &str = "/api/integrations/change-requests/{number}/file";
pub(crate) const THREADS_PATH: &str = "/api/integrations/change-requests/{number}/threads";
pub(crate) const COMMENTS_PATH: &str = "/api/integrations/change-requests/{number}/comments";
pub(crate) const REPLIES_PATH: &str =
    "/api/integrations/change-requests/{number}/threads/{thread}/replies";
pub(crate) const RESOLVED_PATH: &str =
    "/api/integrations/change-requests/{number}/threads/{thread}/resolved";
pub(crate) const REVIEWS_PATH: &str = "/api/integrations/change-requests/{number}/reviews";
pub(crate) const MERGE_PATH: &str = "/api/integrations/change-requests/{number}/merge";
pub(crate) const STATE_PATH: &str = "/api/integrations/change-requests/{number}/state";
pub(crate) const ISSUES_PATH: &str = "/api/integrations/issues";
pub(crate) const ISSUE_PATH: &str = "/api/integrations/issues/{key}";
pub(crate) const COMMENT_PATH: &str =
    "/api/integrations/change-requests/{number}/comments/{comment}";
pub(crate) const REACTIONS_PATH: &str = "/api/integrations/change-requests/{number}/reactions";
pub(crate) const REVIEWER_CANDIDATES_PATH: &str =
    "/api/integrations/change-requests/{number}/reviewer-candidates";
pub(crate) const REVIEWERS_PATH: &str = "/api/integrations/change-requests/{number}/reviewers";
pub(crate) const LABELS_PATH: &str = "/api/integrations/labels";
pub(crate) const CHANGE_LABELS_PATH: &str = "/api/integrations/change-requests/{number}/labels";
pub(crate) const UPDATE_BRANCH_PATH: &str =
    "/api/integrations/change-requests/{number}/update-branch";
pub(crate) const BRANCH_PATH: &str = "/api/integrations/change-requests/{number}/branch";
pub(crate) const AUTO_MERGE_PATH: &str = "/api/integrations/change-requests/{number}/auto-merge";
pub(crate) const REVERT_PATH: &str = "/api/integrations/change-requests/{number}/revert";
pub(crate) const APPROVE_WORKFLOWS_PATH: &str =
    "/api/integrations/change-requests/{number}/approve-workflows";
pub(crate) const VIEWED_PATH: &str = "/api/integrations/change-requests/{number}/viewed";
pub(crate) const CHECKOUT_SOURCE_PATH: &str =
    "/api/integrations/change-requests/{number}/checkout-source";
pub(crate) const CHANGE_REQUEST_SEARCH_PATH: &str = "/api/integrations/change-requests/search";
pub(crate) const CHANGE_REQUEST_STATS_PATH: &str = "/api/integrations/change-requests/stats";
pub(crate) const REFERENCES_PATH: &str = "/api/integrations/references";
pub(crate) const MENTIONS_PATH: &str = "/api/integrations/mentions";
pub(crate) const REPOSITORIES_PATH: &str = "/api/integrations/repositories";
pub(crate) const OWNERS_PATH: &str = "/api/integrations/repositories/owners";
/// A comment or reply, or a merge or state change, is a small JSON body.
const COMMENT_BODY_LIMIT: usize = 64 * 1024;
/// A review carries every line comment drafted for it.
const REVIEW_BODY_LIMIT: usize = 256 * 1024;
/// A new change request's description may be long.
const CREATE_BODY_LIMIT: usize = 256 * 1024;
const TASK_FAILED: &str = "The integration call stopped before it answered";
const EMPTY_COMMENT: &str = "A comment needs some text";
const EMPTY_REVIEW: &str = "A review that does not approve needs a summary or a line comment";
const BACKWARD_RANGE: &str = "A line comment cannot start after the line it ends on";
const NO_HEAD: &str = "A merge needs the head commit that was reviewed";
const NO_EXPECTED_HEAD: &str = "A branch action needs the head commit it was asked about";
const NO_EDIT: &str = "An edit needs a title or a description";
const EMPTY_TITLE: &str = "A title needs some text";
const NO_CHANGE: &str = "A change needs something to add or remove";
const EMPTY_REPOSITORY_NAME: &str = "A repository needs a name";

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
struct IssueSearchQuery {
    connection: String,
    #[serde(default)]
    query: String,
    repo: Option<String>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct IssueQuery {
    connection: String,
    repo: Option<String>,
}

#[derive(Deserialize)]
struct TextBody {
    body: String,
}

#[derive(Deserialize)]
struct ResolvedBody {
    resolved: bool,
}

#[derive(Deserialize)]
struct StateBody {
    state: TargetState,
}

#[derive(Deserialize)]
struct FileQuery {
    host: String,
    repo: String,
    path: String,
}

#[derive(Deserialize)]
struct HostQuery {
    host: String,
}

#[derive(Deserialize)]
struct TextQuery {
    host: String,
    repo: String,
    #[serde(default)]
    query: String,
}

#[derive(Deserialize)]
struct ReferenceQuery {
    host: String,
    repo: String,
    sigil: String,
    #[serde(default)]
    query: String,
}

#[derive(Deserialize)]
struct BranchQuery {
    host: String,
    repo: String,
    expected_head_sha: String,
}

#[derive(Deserialize)]
struct ConnectionQuery {
    connection: String,
}

#[derive(Deserialize)]
struct RepositorySearchQuery {
    connection: String,
    #[serde(default)]
    query: String,
    cursor: Option<String>,
}

/// What the web UI reads of the connected services: change requests, their
/// files and threads, issues and repositories. Each is user content and
/// carries no secret the server issues, so the hub gzips them under the
/// rule of [`compressed`](crate::compression::compressed).
pub(crate) fn reads() -> Router<Arc<AppState>> {
    Router::new()
        .route(REPOSITORY_PATH, get(repository))
        .route(CHANGE_REQUESTS_PATH, get(list))
        .route(CHANGE_REQUEST_PATH, get(detail))
        .route(CHECKS_PATH, get(checks))
        .route(FILES_PATH, get(files))
        .route(FILE_PATH, get(file))
        .route(THREADS_PATH, get(threads))
        .route(ISSUES_PATH, get(issues))
        .route(ISSUE_PATH, get(issue))
        .route(REVIEWER_CANDIDATES_PATH, get(reviewer_candidates))
        .route(LABELS_PATH, get(label_candidates))
        .route(VIEWED_PATH, get(viewed))
        .route(CHECKOUT_SOURCE_PATH, get(checkout_source))
        .route(REFERENCES_PATH, get(references))
        .route(MENTIONS_PATH, get(mentions))
        .route(REPOSITORIES_PATH, get(repositories))
        .route(OWNERS_PATH, get(owners))
}

/// The connections, which hold credentials, every change to a service, and
/// the searches a page posts.
pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            CHANGE_REQUESTS_PATH,
            post(create).layer(DefaultBodyLimit::max(CREATE_BODY_LIMIT)),
        )
        .route(
            CHANGE_REQUEST_PATH,
            patch(edit).layer(DefaultBodyLimit::max(CREATE_BODY_LIMIT)),
        )
        .route(
            VIEWED_PATH,
            put(set_viewed).layer(DefaultBodyLimit::max(REVIEW_BODY_LIMIT)),
        )
        .route(
            CHANGE_REQUEST_SEARCH_PATH,
            post(search).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            CHANGE_REQUEST_STATS_PATH,
            post(stats).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            REPOSITORIES_PATH,
            post(create_repository).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(INTEGRATIONS_PATH, get(overview))
        .route(CONNECTIONS_PATH, post(connect))
        .route(CONNECTION_PATH, delete(disconnect))
        .route(CONNECTION_PROBE_PATH, post(probe))
        .route(
            COMMENTS_PATH,
            post(comment).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            REPLIES_PATH,
            post(reply).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            RESOLVED_PATH,
            put(resolve).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            REVIEWS_PATH,
            post(review).layer(DefaultBodyLimit::max(REVIEW_BODY_LIMIT)),
        )
        .route(
            MERGE_PATH,
            post(merge).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            STATE_PATH,
            put(set_state).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            COMMENT_PATH,
            patch(edit_comment)
                .delete(delete_comment)
                .layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            REACTIONS_PATH,
            put(react).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            REVIEWERS_PATH,
            post(set_reviewers).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            CHANGE_LABELS_PATH,
            post(set_labels).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            UPDATE_BRANCH_PATH,
            post(update_branch).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(BRANCH_PATH, delete(delete_branch))
        .route(
            AUTO_MERGE_PATH,
            put(set_auto_merge).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(REVERT_PATH, post(revert))
        .route(
            APPROVE_WORKFLOWS_PATH,
            post(approve_workflows).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
}

/// What can be connected, what is, and whether the request came over
/// Tailscale, where a page on plain HTTP may still send a token.
#[derive(Serialize)]
struct OverviewAnswer {
    #[serde(flatten)]
    overview: Overview,
    tailnet: bool,
}

/// `GET /api/integrations`: the [`OverviewAnswer`].
async fn overview(
    State(state): State<Arc<AppState>>,
    Extension(Tailnet(tailnet)): Extension<Tailnet>,
) -> Json<OverviewAnswer> {
    Json(OverviewAnswer {
        overview: state.integrations.overview(),
        tailnet,
    })
}

/// `POST /api/integrations/connections`: probes the credential, then saves
/// the connection in place of any to the same service and host.
async fn connect(
    State(state): State<Arc<AppState>>,
    body: Result<Json<NewConnection>, JsonRejection>,
) -> Result<(StatusCode, Json<ConnectionView>), Refusal> {
    let Json(new) = body.map_err(rejected)?;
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

/// `GET /api/integrations/repository?host&repo`: what opening a change
/// request there starts from.
async fn repository(
    State(state): State<Arc<AppState>>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<Repository>, Refusal> {
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = RepoRef::parse(&query.repo)?;
    on_change_requests(&state, query.host, move |service, connection| {
        service.repository(connection, &repo)
    })
    .await
    .map(Json)
}

/// `POST /api/integrations/change-requests?host&repo`: opens a change
/// request from one branch of the repository into another.
async fn create(
    State(state): State<Arc<AppState>>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<NewChangeRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ChangeRequest>), Refusal> {
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = RepoRef::parse(&query.repo)?;
    let Json(change) = body.map_err(rejected)?;
    on_review(&state, query.host, move |review, connection| {
        review.create(connection, &repo, &change)
    })
    .await
    .map(|created| (StatusCode::CREATED, Json(created)))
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

/// `POST .../{number}/comments?host&repo`: a conversation comment.
async fn comment(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<TextBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Comment>), Refusal> {
    let (host, change) = addressed(number, query)?;
    let text = filled(body)?;
    on_review(&state, host, move |review, connection| {
        review.comment(connection, &change, &text)
    })
    .await
    .map(|comment| (StatusCode::CREATED, Json(comment)))
}

/// `POST .../{number}/threads/{thread}/replies?host&repo`.
async fn reply(
    State(state): State<Arc<AppState>>,
    path: Result<Path<(u64, String)>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<TextBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Comment>), Refusal> {
    let (host, change, thread) = threaded(path, query)?;
    let text = filled(body)?;
    on_review(&state, host, move |review, connection| {
        review.reply(connection, &change, &thread, &text)
    })
    .await
    .map(|comment| (StatusCode::CREATED, Json(comment)))
}

/// `PUT .../{number}/threads/{thread}/resolved?host&repo`.
async fn resolve(
    State(state): State<Arc<AppState>>,
    path: Result<Path<(u64, String)>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<ResolvedBody>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change, thread) = threaded(path, query)?;
    let Json(ResolvedBody { resolved }) = body.map_err(rejected)?;
    on_review(&state, host, move |review, connection| {
        review.set_resolved(connection, &change, &thread, resolved)
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `POST .../{number}/reviews?host&repo`: the verdict with every drafted
/// line comment.
async fn review(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<ReviewSubmission>, JsonRejection>,
) -> Result<(StatusCode, Json<Review>), Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(submission) = body.map_err(rejected)?;
    if submission.verdict != ReviewVerdict::Approve
        && submission.body.trim().is_empty()
        && submission.comments.is_empty()
    {
        return Err(Refusal::invalid(EMPTY_REVIEW));
    }
    if submission
        .comments
        .iter()
        .any(|comment| comment.body.trim().is_empty())
    {
        return Err(Refusal::invalid(EMPTY_COMMENT));
    }
    if submission
        .comments
        .iter()
        .any(|comment| comment.start_line.is_some_and(|start| start > comment.line))
    {
        return Err(Refusal::invalid(BACKWARD_RANGE));
    }
    on_review(&state, host, move |review, connection| {
        review.submit_review(connection, &change, &submission)
    })
    .await
    .map(|review| (StatusCode::CREATED, Json(review)))
}

/// `POST .../{number}/merge?host&repo`: refused with `conflict` when the
/// head moved past `expected_head_sha` or the change cannot merge.
async fn merge(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<MergeSubmission>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(submission) = body.map_err(rejected)?;
    if submission.expected_head_sha.trim().is_empty() {
        return Err(Refusal::invalid(NO_HEAD));
    }
    on_review(&state, host, move |review, connection| {
        review.merge(connection, &change, &submission)
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `PUT .../{number}/state?host&repo`: close, reopen, mark ready or turn
/// back into a draft.
async fn set_state(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<StateBody>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(StateBody { state: target }) = body.map_err(rejected)?;
    on_review(&state, host, move |review, connection| {
        review.set_state(connection, &change, target)
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `GET /api/integrations/issues?connection&query&repo&cursor`.
async fn issues(
    State(state): State<Arc<AppState>>,
    query: Result<Query<IssueSearchQuery>, QueryRejection>,
) -> Result<Json<Page<Issue>>, Refusal> {
    let Query(params) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = params.repo.as_deref().map(RepoRef::parse).transpose()?;
    let hub = Arc::clone(&state.integrations);
    let page = spawn_blocking(move || {
        hub.with_issues(&params.connection, |tracker, connection| {
            tracker.search(
                connection,
                repo.as_ref(),
                &params.query,
                params.cursor.as_deref(),
            )
        })
    })
    .await??;
    Ok(Json(page))
}

/// `GET /api/integrations/issues/{key}?connection&repo`.
async fn issue(
    State(state): State<Arc<AppState>>,
    key: Result<Path<String>, PathRejection>,
    query: Result<Query<IssueQuery>, QueryRejection>,
) -> Result<Json<IssueDetail>, Refusal> {
    let Path(key) = key.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Query(params) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = params.repo.as_deref().map(RepoRef::parse).transpose()?;
    let hub = Arc::clone(&state.integrations);
    let detail = spawn_blocking(move || {
        hub.with_issues(&params.connection, |tracker, connection| {
            tracker.issue(connection, repo.as_ref(), &key)
        })
    })
    .await??;
    Ok(Json(detail))
}

/// `PATCH /api/integrations/change-requests/{number}?host&repo`: a new
/// title, description, or both.
async fn edit(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<ChangeRequestEdit>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(edit) = body.map_err(rejected)?;
    if edit.title.is_none() && edit.body.is_none() {
        return Err(Refusal::invalid(NO_EDIT));
    }
    if edit
        .title
        .as_deref()
        .is_some_and(|title| title.trim().is_empty())
    {
        return Err(Refusal::invalid(EMPTY_TITLE));
    }
    on_hub(&state, move |hub| {
        hub.with_editing(&host, |editing, connection| {
            editing.edit(connection, &change, &edit)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `PATCH .../{number}/comments/{comment}?host&repo`: the signed-in
/// account's own comment, rewritten.
async fn edit_comment(
    State(state): State<Arc<AppState>>,
    path: Result<Path<(u64, String)>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<TextBody>, JsonRejection>,
) -> Result<Json<Comment>, Refusal> {
    let (host, change, comment) = threaded(path, query)?;
    let text = filled(body)?;
    on_hub(&state, move |hub| {
        hub.with_editing(&host, |editing, connection| {
            editing.edit_comment(connection, &change, &comment, &text)
        })
    })
    .await
    .map(Json)
}

/// `DELETE .../{number}/comments/{comment}?host&repo`.
async fn delete_comment(
    State(state): State<Arc<AppState>>,
    path: Result<Path<(u64, String)>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change, comment) = threaded(path, query)?;
    on_hub(&state, move |hub| {
        hub.with_editing(&host, |editing, connection| {
            editing.delete_comment(connection, &change, &comment)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `PUT .../{number}/reactions?host&repo`: one reaction on or off.
async fn react(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<ReactionChange>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(reaction) = body.map_err(rejected)?;
    on_hub(&state, move |hub| {
        hub.with_editing(&host, |editing, connection| {
            editing.react(connection, &change, &reaction)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `GET .../{number}/reviewer-candidates?host&repo&query`.
async fn reviewer_candidates(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<TextQuery>, QueryRejection>,
) -> Result<Json<Listing<Participant>>, Refusal> {
    let Path(number) = number.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let change = ChangeRequestRef {
        repo: RepoRef::parse(&query.repo)?,
        number,
    };
    on_hub(&state, move |hub| {
        hub.with_triage(&query.host, |triage, connection| {
            triage.reviewer_candidates(connection, &change, &query.query)
        })
    })
    .await
    .map(Json)
}

/// `POST .../{number}/reviewers?host&repo`: asks for reviews and takes
/// requests back.
async fn set_reviewers(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<ReviewerChange>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(reviewers) = body.map_err(rejected)?;
    if reviewers.add.is_empty() && reviewers.remove.is_empty() {
        return Err(Refusal::invalid(NO_CHANGE));
    }
    on_hub(&state, move |hub| {
        hub.write_triage(&host, |triage, connection| {
            triage.set_reviewers(connection, &change, &reviewers)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `GET /api/integrations/labels?host&repo`: every label of the repository.
async fn label_candidates(
    State(state): State<Arc<AppState>>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<Listing<Label>>, Refusal> {
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = RepoRef::parse(&query.repo)?;
    on_hub(&state, move |hub| {
        hub.with_triage(&query.host, |triage, connection| {
            triage.label_candidates(connection, &repo)
        })
    })
    .await
    .map(Json)
}

/// `POST .../{number}/labels?host&repo`: labels on and off, by name.
async fn set_labels(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<LabelChange>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(labels) = body.map_err(rejected)?;
    if labels.add.is_empty() && labels.remove.is_empty() {
        return Err(Refusal::invalid(NO_CHANGE));
    }
    on_hub(&state, move |hub| {
        hub.write_triage(&host, |triage, connection| {
            triage.set_labels(connection, &change, &labels)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `POST .../{number}/update-branch?host&repo`: brings the head up to date
/// with its base.
async fn update_branch(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<BranchUpdate>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(update) = body.map_err(rejected)?;
    expected(&update.expected_head_sha)?;
    on_hub(&state, move |hub| {
        hub.with_branches(&host, |branches, connection| {
            branches.update_branch(connection, &change, &update)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `DELETE .../{number}/branch?host&repo&expected_head_sha`: deletes the
/// head branch of a closed or merged change request.
async fn delete_branch(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<BranchQuery>, QueryRejection>,
) -> Result<StatusCode, Refusal> {
    let Path(number) = number.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    expected(&query.expected_head_sha)?;
    let change = ChangeRequestRef {
        repo: RepoRef::parse(&query.repo)?,
        number,
    };
    on_hub(&state, move |hub| {
        hub.with_branches(&query.host, |branches, connection| {
            branches.delete_branch(connection, &change, &query.expected_head_sha)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `PUT .../{number}/auto-merge?host&repo`: arms auto-merge with a method,
/// or disarms it with none.
async fn set_auto_merge(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<AutoMergeChange>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(auto_merge) = body.map_err(rejected)?;
    expected(&auto_merge.expected_head_sha)?;
    on_hub(&state, move |hub| {
        hub.with_branches(&host, |branches, connection| {
            branches.set_auto_merge(connection, &change, &auto_merge)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `POST .../{number}/revert?host&repo`: opens a change request that
/// reverts a merged one, and answers it.
async fn revert(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<(StatusCode, Json<ChangeRequest>), Refusal> {
    let (host, change) = addressed(number, query)?;
    on_hub(&state, move |hub| {
        hub.with_branches(&host, |branches, connection| {
            branches.revert(connection, &change)
        })
    })
    .await
    .map(|reverting| (StatusCode::CREATED, Json(reverting)))
}

/// `POST .../{number}/approve-workflows?host&repo`.
async fn approve_workflows(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<ExpectedHead>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(ExpectedHead { expected_head_sha }) = body.map_err(rejected)?;
    expected(&expected_head_sha)?;
    on_hub(&state, move |hub| {
        hub.with_branches(&host, |branches, connection| {
            branches.approve_workflows(connection, &change, &expected_head_sha)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `GET .../{number}/viewed?host&repo`.
async fn viewed(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<Items<ViewedFile>>, Refusal> {
    let (host, change) = addressed(number, query)?;
    on_hub(&state, move |hub| {
        hub.with_viewed_files(&host, |viewed, connection| {
            viewed.viewed(connection, &change)
        })
    })
    .await
    .map(|items| Json(Items { items }))
}

/// `PUT .../{number}/viewed?host&repo`: marks files viewed or not.
async fn set_viewed(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
    body: Result<Json<ViewedChange>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let (host, change) = addressed(number, query)?;
    let Json(marks) = body.map_err(rejected)?;
    marks.check()?;
    on_hub(&state, move |hub| {
        hub.write_viewed_files(&host, |viewed, connection| {
            viewed.set_viewed(connection, &change, &marks.paths, marks.viewed)
        })
    })
    .await
    .map(|()| StatusCode::NO_CONTENT)
}

/// `GET .../{number}/checkout-source?host&repo`: where to fetch the head
/// from.
async fn checkout_source(
    State(state): State<Arc<AppState>>,
    number: Result<Path<u64>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<Json<CheckoutSource>, Refusal> {
    let (host, change) = addressed(number, query)?;
    on_change_requests(&state, host, move |service, connection| {
        service.checkout_source(connection, &change)
    })
    .await
    .map(Json)
}

/// `POST /api/integrations/change-requests/search?host`: change requests
/// across repositories, with each repository's failure beside the rest.
async fn search(
    State(state): State<Arc<AppState>>,
    query: Result<Query<HostQuery>, QueryRejection>,
    body: Result<Json<SearchQuery>, JsonRejection>,
) -> Result<Json<SearchResult>, Refusal> {
    let Query(HostQuery { host }) =
        query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Json(search) = body.map_err(rejected)?;
    search.check()?;
    on_change_requests(&state, host, move |service, connection| {
        service.search_change_requests(connection, &search)
    })
    .await
    .map(Json)
}

/// `POST /api/integrations/change-requests/stats?host`: changed lines of
/// several change requests at once.
async fn stats(
    State(state): State<Arc<AppState>>,
    query: Result<Query<HostQuery>, QueryRejection>,
    body: Result<Json<StatsQuery>, JsonRejection>,
) -> Result<Json<Items<ChangeStats>>, Refusal> {
    let Query(HostQuery { host }) =
        query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Json(wanted) = body.map_err(rejected)?;
    wanted.check()?;
    on_change_requests(&state, host, move |service, connection| {
        service.stats(connection, &wanted.items)
    })
    .await
    .map(|items| Json(Items { items }))
}

/// `GET /api/integrations/references?host&repo&sigil&query`.
async fn references(
    State(state): State<Arc<AppState>>,
    query: Result<Query<ReferenceQuery>, QueryRejection>,
) -> Result<Json<Items<Reference>>, Refusal> {
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = RepoRef::parse(&query.repo)?;
    on_hub(&state, move |hub| {
        hub.with_references(&query.host, |references, connection| {
            references.references(connection, &repo, &query.sigil, &query.query)
        })
    })
    .await
    .map(|items| Json(Items { items }))
}

/// `GET /api/integrations/mentions?host&repo&query`.
async fn mentions(
    State(state): State<Arc<AppState>>,
    query: Result<Query<TextQuery>, QueryRejection>,
) -> Result<Json<Items<Participant>>, Refusal> {
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let repo = RepoRef::parse(&query.repo)?;
    on_hub(&state, move |hub| {
        hub.with_references(&query.host, |references, connection| {
            references.mentions(connection, &repo, &query.query)
        })
    })
    .await
    .map(|items| Json(Items { items }))
}

/// `GET /api/integrations/repositories?connection&query&cursor`.
async fn repositories(
    State(state): State<Arc<AppState>>,
    query: Result<Query<RepositorySearchQuery>, QueryRejection>,
) -> Result<Json<Page<RepositorySummary>>, Refusal> {
    let Query(params) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    on_hub(&state, move |hub| {
        hub.with_repositories(&params.connection, |repositories, connection| {
            repositories.search_repositories(connection, &params.query, params.cursor.as_deref())
        })
    })
    .await
    .map(Json)
}

/// `GET /api/integrations/repositories/owners?connection`.
async fn owners(
    State(state): State<Arc<AppState>>,
    query: Result<Query<ConnectionQuery>, QueryRejection>,
) -> Result<Json<Items<Owner>>, Refusal> {
    let Query(ConnectionQuery { connection: id }) =
        query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    on_hub(&state, move |hub| {
        hub.with_repositories(&id, |repositories, connection| {
            repositories.owners(connection)
        })
    })
    .await
    .map(|items| Json(Items { items }))
}

/// `POST /api/integrations/repositories?connection`: creates a repository
/// to publish a project to.
async fn create_repository(
    State(state): State<Arc<AppState>>,
    query: Result<Query<ConnectionQuery>, QueryRejection>,
    body: Result<Json<NewRepository>, JsonRejection>,
) -> Result<(StatusCode, Json<RepositorySummary>), Refusal> {
    let Query(ConnectionQuery { connection: id }) =
        query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Json(repository) = body.map_err(rejected)?;
    if repository.name.trim().is_empty() {
        return Err(Refusal::invalid(EMPTY_REPOSITORY_NAME));
    }
    on_hub(&state, move |hub| {
        hub.write_repositories(&id, |repositories, connection| {
            repositories.create_repository(connection, &repository)
        })
    })
    .await
    .map(|created| (StatusCode::CREATED, Json(created)))
}

fn expected(head: &str) -> Result<(), Refusal> {
    if head.trim().is_empty() {
        return Err(Refusal::invalid(NO_EXPECTED_HEAD));
    }
    Ok(())
}

fn rejected(rejection: JsonRejection) -> Refusal {
    Refusal::invalid(rejection.body_text())
}

/// The text of a comment body, refused when there is none.
fn filled(body: Result<Json<TextBody>, JsonRejection>) -> Result<String, Refusal> {
    let Json(TextBody { body }) = body.map_err(rejected)?;
    if body.trim().is_empty() {
        return Err(Refusal::invalid(EMPTY_COMMENT));
    }
    Ok(body)
}

fn threaded(
    path: Result<Path<(u64, String)>, PathRejection>,
    query: Result<Query<RepoQuery>, QueryRejection>,
) -> Result<(String, ChangeRequestRef, String), Refusal> {
    let Path((number, thread)) =
        path.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let Query(query) = query.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let change = ChangeRequestRef {
        repo: RepoRef::parse(&query.repo)?,
        number,
    };
    Ok((query.host, change, thread))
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

/// Runs `call` against the hub off the runtime.
async fn on_hub<T: Send + 'static>(
    state: &AppState,
    call: impl FnOnce(&Hub) -> Result<T, IntegrationError> + Send + 'static,
) -> Result<T, Refusal> {
    let hub = Arc::clone(&state.integrations);
    Ok(spawn_blocking(move || call(&hub)).await??)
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

/// Runs the write `call` off the runtime against the connection for exactly
/// `host`. The hub drops the connection's kept answers afterwards.
async fn on_review<T: Send + 'static>(
    state: &AppState,
    host: String,
    call: impl FnOnce(&dyn ChangeRequestReview, &Connection) -> Result<T, IntegrationError>
    + Send
    + 'static,
) -> Result<T, Refusal> {
    let hub = Arc::clone(&state.integrations);
    Ok(spawn_blocking(move || hub.with_review(&host, call)).await??)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    #[cfg(debug_assertions)]
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    #[cfg(debug_assertions)]
    use caudra_integrations::fixture::Fixtures;
    use caudra_integrations::hub::{NOT_CONNECTED, NOT_OFFERED};
    use caudra_integrations::transport::{Request, Response, Transport, TransportError};
    use caudra_storage::integrations::{connections_path, credential_path};
    #[cfg(debug_assertions)]
    use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        BACKWARD_RANGE, CHANGE_REQUEST_SEARCH_PATH, CHANGE_REQUEST_STATS_PATH,
        CHANGE_REQUESTS_PATH, COMMENT_BODY_LIMIT, CONNECTIONS_PATH, EMPTY_COMMENT, EMPTY_REVIEW,
        INTEGRATIONS_PATH, ISSUES_PATH, LABELS_PATH, NO_CHANGE, NO_EDIT, NO_EXPECTED_HEAD, NO_HEAD,
        OWNERS_PATH, REPOSITORIES_PATH, REPOSITORY_PATH, REVIEW_BODY_LIMIT,
    };
    #[cfg(debug_assertions)]
    use super::{MENTIONS_PATH, REFERENCES_PATH};
    #[cfg(debug_assertions)]
    use crate::remote_media::TICKETS_PATH;
    #[cfg(debug_assertions)]
    use crate::test_server::gunzip;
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
    const NOT_ALLOWED: u16 = 405;
    const CREATED: u16 = 201;
    const NUMBER: u64 = 7;
    const HEAD: &str = "headsha";
    const TEXT: &str = "Looks good";
    const WHEN: &str = "2026-01-02T03:04:05Z";
    const ISSUE_COMMENTS_URL: &str = "https://api.github.com/repos/octo/hello/issues/7/comments";
    const REVIEWS_URL: &str = "https://api.github.com/repos/octo/hello/pulls/7/reviews";
    const MERGE_URL: &str = "https://api.github.com/repos/octo/hello/pulls/7/merge";
    const NOT_SENT: &[&str] = &[];
    /// The canned answers the browser end-to-end runs point
    /// `CAUDRA_INTEGRATIONS_FIXTURES` at.
    #[cfg(debug_assertions)]
    const E2E_FIXTURES: &str = "web/e2e/fixtures/integrations";
    #[cfg(debug_assertions)]
    const GZIP: &str = "gzip";
    #[cfg(debug_assertions)]
    const E2E_HEAD: &str = "c0ffee0000000000000000000000000000000007";
    #[cfg(debug_assertions)]
    const E2E_THREAD: &str = "PRRT_kwDOhello0001";
    #[cfg(debug_assertions)]
    const E2E_GITHUB_ISSUE: &str = "octo/hello#3";
    #[cfg(debug_assertions)]
    const E2E_GITHUB_ISSUE_PATH: &str = "octo%2Fhello%233";
    #[cfg(debug_assertions)]
    const E2E_ISSUE_NUMBER: u64 = 3;
    #[cfg(debug_assertions)]
    const E2E_JIRA_ISSUE: &str = "ACME-1";
    #[cfg(debug_assertions)]
    const E2E_JIRA_OTHER_ISSUE: &str = "ACME-2";
    #[cfg(debug_assertions)]
    const E2E_JIRA_NAME: &str = "Ada Lovelace";
    #[cfg(debug_assertions)]
    const CODE_FENCE: &str = "```text";
    #[cfg(debug_assertions)]
    const GITLAB: &str = "gitlab";
    #[cfg(debug_assertions)]
    const GITLAB_HOST: &str = "gitlab.example.test";
    #[cfg(debug_assertions)]
    const E2E_GITLAB_LOGIN: &str = "ada";
    #[cfg(debug_assertions)]
    const E2E_GITLAB_THREAD: &str = "d1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0";
    const JIRA: &str = "jira";
    const JIRA_SITE: &str = "acme.atlassian.net";
    const JIRA_EMAIL: &str = "ada@acme.example";
    const JIRA_MYSELF_URL: &str = "https://acme.atlassian.net/rest/api/3/myself";
    const ISSUE_KEY_PATH: &str = "%2312";
    const ISSUE_TWELVE_URL: &str = "https://api.github.com/repos/octo/hello/issues/12";
    const REPO_URL: &str = "https://api.github.com/repos/octo/hello";
    const PULLS_URL: &str = "https://api.github.com/repos/octo/hello/pulls";
    const NEW_HEAD: &str = "feature2";
    const DEFAULT_BRANCH: &str = "main";
    const NEW_TITLE: &str = "Add a farewell";
    const UNPROCESSABLE: u16 = 422;
    const ALREADY_EXISTS: &str = "A pull request already exists for octo:feature2.";
    #[cfg(debug_assertions)]
    const E2E_NEW_NUMBER: u64 = 8;
    /// The signed-in account's own comments on #7, and another's.
    const E2E_OWN_COMMENT: &str = "IC_kwDOhello0003";
    const E2E_OWN_LINE_COMMENT: &str = "PRRC_kwDOhello0001";
    const E2E_OTHERS_COMMENT: &str = "IC_kwDOhello0001";
    const E2E_CANDIDATE: &str = "grace";
    const E2E_TEAM: &str = "octo/core";
    const E2E_LABEL: &str = "bug";
    const E2E_MAIN: &str = "src/main.rs";
    const E2E_LOGO: &str = "assets/logo.png";
    const E2E_GREETING: &str = "src/greeting.rs";
    /// #8 is closed, #9 merged and reverted by #10, #11 waits on workflow
    /// approval from a fork.
    const E2E_CLOSED: u64 = 8;
    const E2E_CLOSED_HEAD: &str = "fa2e110000000000000000000000000000000008";
    const E2E_MERGED: u64 = 9;
    const E2E_REVERTING: u64 = 10;
    const E2E_FROM_FORK: u64 = 11;
    const E2E_FORK_HEAD: &str = "f0f0f00000000000000000000000000000000011";
    #[cfg(debug_assertions)]
    const E2E_FORK_BRANCH: &str = "typo";
    #[cfg(debug_assertions)]
    const E2E_FORK_PULL_HEAD: &str = "refs/pull/11/head";
    /// The one file #11 changes.
    #[cfg(debug_assertions)]
    const E2E_FORK_FILE: &str = "README.md";
    #[cfg(debug_assertions)]
    const E2E_PULL_HEAD: &str = "refs/pull/7/head";
    #[cfg(debug_assertions)]
    const E2E_VIEWER: &str = "ada";
    /// The organization the viewer may create repositories in.
    #[cfg(debug_assertions)]
    const E2E_ORGANIZATION: &str = "octo";
    #[cfg(debug_assertions)]
    const E2E_NEW_REPOSITORY: &str = "new-project";
    /// Ada's own note on !7.
    #[cfg(debug_assertions)]
    const E2E_GITLAB_OWN_NOTE: &str = "102";
    /// !7's reviewer, and a project member who is not one yet.
    #[cfg(debug_assertions)]
    const E2E_GITLAB_REVIEWER: &str = "linus";
    #[cfg(debug_assertions)]
    const E2E_GITLAB_MEMBER: &str = "charles";
    /// !9 is merged from a branch that may go.
    #[cfg(debug_assertions)]
    const E2E_GITLAB_MERGED: u64 = 9;
    #[cfg(debug_assertions)]
    const E2E_GITLAB_MERGED_HEAD: &str = "fa2e110000000000000000000000000000000009";
    #[cfg(debug_assertions)]
    const E2E_GITLAB_MERGE_HEAD: &str = "refs/merge-requests/7/head";
    /// The second page of the search, and the draft a title search finds.
    #[cfg(debug_assertions)]
    const E2E_GITLAB_SEARCHED: u64 = 12;
    #[cfg(debug_assertions)]
    const E2E_GITLAB_DRAFT: u64 = 13;
    #[cfg(debug_assertions)]
    const E2E_GITLAB_ISSUE: u64 = 3;
    #[cfg(debug_assertions)]
    const E2E_GITLAB_SUBGROUP: &str = "octo/engines";
    #[cfg(debug_assertions)]
    const GITEA: &str = "gitea";
    #[cfg(debug_assertions)]
    const FORGEJO: &str = "forgejo";
    #[cfg(debug_assertions)]
    const CODEBERG: &str = "codeberg";
    #[cfg(debug_assertions)]
    const GITEA_HOST: &str = "gitea.example.test";
    #[cfg(debug_assertions)]
    const FORGEJO_HOST: &str = "forgejo.example.test";
    #[cfg(debug_assertions)]
    const CODEBERG_HOST: &str = "codeberg.org";
    #[cfg(debug_assertions)]
    const CODEBERG_ONLY: &str = "Codeberg connects only to codeberg.org";
    #[cfg(debug_assertions)]
    const CONNECT_AS_CODEBERG: &str = "Connect codeberg.org as Codeberg";
    #[cfg(debug_assertions)]
    const RUNS_FORGEJO: &str = "This server runs Forgejo. Connect it as Forgejo";
    #[cfg(debug_assertions)]
    const FORGEJO_HOST_TAKEN: &str =
        "forgejo.example.test is already connected as Forgejo. Disconnect it there first";
    /// The Gitea-family #7's review thread, a reviewer's line comment.
    #[cfg(debug_assertions)]
    const E2E_GITEA_THREAD: &str = "3001";
    #[cfg(debug_assertions)]
    const E2E_GITEA_RANGE_START: u64 = 3;
    #[cfg(debug_assertions)]
    const E2E_GITEA_LINE: u64 = 4;
    /// The status contexts on #7's head, and Gitea's run that waits for
    /// approval beside them.
    #[cfg(debug_assertions)]
    const E2E_GITEA_STATUSES: usize = 2;
    #[cfg(debug_assertions)]
    const E2E_GITEA_WAITING_RUN: &str = "Add a greeting";
    #[cfg(debug_assertions)]
    const E2E_GITEA_ATTACHMENT: &str = "7a1c0de0-0000-4000-8000-000000000003";
    #[cfg(debug_assertions)]
    const PNG_TYPE: &str = "image/png";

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

    fn issues(server: &TestServer, token: &str, query: &str) -> Value {
        let reply = send(
            server,
            token,
            Method::GET,
            &format!("{ISSUES_PATH}?{query}"),
            None,
        );
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        body(&reply)
    }

    /// `key` as it stands in the path, already encoded.
    fn issue(server: &TestServer, token: &str, key: &str, connection: &str) -> Value {
        let reply = send(
            server,
            token,
            Method::GET,
            &format!("{ISSUES_PATH}/{key}?connection={connection}&repo={REPO}"),
            None,
        );
        body(&reply)
    }

    fn connect_jira(server: &TestServer, token: &str) -> Reply {
        send(
            server,
            token,
            Method::POST,
            CONNECTIONS_PATH,
            Some(json!({
                "integration": JIRA, "host": JIRA_SITE, "source": "token",
                "fields": { "email": JIRA_EMAIL, "token": TOKEN },
            })),
        )
    }

    fn change_path(suffix: &str) -> String {
        format!("{CHANGE_REQUESTS_PATH}/{NUMBER}{suffix}?host={HOST}&repo={REPO}")
    }

    fn detail() -> Value {
        json!({ "data": { "repository": { "viewerPermission": "WRITE", "pullRequest": {
            "number": NUMBER, "title": "Add a thing", "url": "https://github.com/octo/hello/pull/7",
            "state": "OPEN", "isDraft": false, "author": null,
            "headRefName": "feature", "headRefOid": HEAD, "baseRefName": "main",
            "createdAt": WHEN, "updatedAt": WHEN, "comments": { "totalCount": 0 },
            "reviewDecision": null, "additions": 1, "deletions": 0, "changedFiles": 1,
            "commits": { "nodes": [] },
            "body": "", "locked": false, "mergeStateStatus": "CLEAN",
            "viewerCanUpdate": true, "viewerCanUpdateBranch": true, "viewerDidAuthor": false,
            "conversation": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
            "reviews": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
        } } } })
    }

    fn rest_comment() -> Value {
        json!({
            "node_id": "IC_1", "body": TEXT, "created_at": WHEN, "updated_at": WHEN,
            "html_url": null, "user": { "login": LOGIN, "html_url": null },
        })
    }

    /// What was sent after connecting.
    fn sent_since_connect(recorder: &Recorder) -> Vec<String> {
        recorder
            .sent()
            .into_iter()
            .filter(|url| url != USER_URL)
            .collect()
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
        assert_eq!(listed["tailnet"], false);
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
            json!({ "error": format!("{NOT_CONNECTED} {HOST}"), "reason": "not_connected", "retry_at": null })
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

    fn new_change(head: &str, title: &str) -> Value {
        json!({ "head": head, "base": DEFAULT_BRANCH, "title": title, "body": TEXT, "draft": false })
    }

    fn create(server: &TestServer, token: &str, sent: Option<Value>) -> Reply {
        send(server, token, Method::POST, &list_path(), sent)
    }

    #[test]
    fn the_repository_names_its_default_branch() {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);
        recorder.reply(
            REPO_URL,
            OK,
            &[],
            &json!({ "default_branch": DEFAULT_BRANCH, "permissions": { "push": false } }),
        );

        let reply = send(
            &server,
            &token,
            Method::GET,
            &format!("{REPOSITORY_PATH}?host={HOST}&repo={REPO}"),
            None,
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            body(&reply),
            json!({ "default_branch": DEFAULT_BRANCH, "can_create": false, "clone_urls": null })
        );
    }

    #[test]
    fn creating_drops_the_kept_reads_and_answers_the_new_change_request() {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);
        recorder.reply(GRAPHQL_URL, OK, &[], &detail());
        recorder.reply(PULLS_URL, CREATED, &[], &json!({ "number": NUMBER }));
        let read = || send(&server, &token, Method::GET, &change_path(""), None);

        read();
        read();
        let created = create(&server, &token, Some(new_change(NEW_HEAD, NEW_TITLE)));
        read();

        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        assert_eq!(body(&created)["number"], NUMBER);
        assert_eq!(
            sent_since_connect(&recorder),
            [GRAPHQL_URL, PULLS_URL, GRAPHQL_URL, GRAPHQL_URL]
        );
    }

    #[test]
    fn a_pull_request_already_open_on_the_branches_is_a_conflict() {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);
        recorder.reply(
            PULLS_URL,
            UNPROCESSABLE,
            &[],
            &json!({ "message": "Validation Failed", "errors": [
                { "resource": "PullRequest", "code": "custom", "message": ALREADY_EXISTS }
            ] }),
        );

        let refused = create(&server, &token, Some(new_change(NEW_HEAD, NEW_TITLE)));

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "conflict");
        assert_eq!(body(&refused)["error"], ALREADY_EXISTS);
    }

    #[test_case(Some(new_change(NEW_HEAD, "")); "no_title")]
    #[test_case(Some(new_change("octo:feature2", NEW_TITLE)); "head_in_a_fork")]
    #[test_case(Some(json!({ "head": NEW_HEAD, "title": NEW_TITLE })); "missing_fields")]
    #[test_case(None; "no_body")]
    fn an_incomplete_create_is_invalid_and_unsent(sent: Option<Value>) {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);

        let refused = create(&server, &token, sent);

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "invalid");
        assert_eq!(sent_since_connect(&recorder), NOT_SENT);
    }

    #[test]
    fn a_write_drops_the_kept_reads_of_its_connection() {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);
        recorder.reply(GRAPHQL_URL, OK, &[], &detail());
        recorder.reply(ISSUE_COMMENTS_URL, CREATED, &[], &rest_comment());
        let read = || send(&server, &token, Method::GET, &change_path(""), None);

        assert_eq!(read().status, StatusCode::OK);
        read();
        let written = send(
            &server,
            &token,
            Method::POST,
            &change_path("/comments"),
            Some(json!({ "body": TEXT })),
        );
        read();

        assert_eq!(written.status, StatusCode::CREATED, "{}", written.body);
        assert_eq!(body(&written)["id"], "IC_1");
        assert_eq!(
            sent_since_connect(&recorder),
            [GRAPHQL_URL, ISSUE_COMMENTS_URL, GRAPHQL_URL]
        );
    }

    #[test_case("/comments", Some(json!({ "body": "  " })), EMPTY_COMMENT; "blank_comment")]
    #[test_case("/threads/PRRT_1/replies", Some(json!({ "body": "" })), EMPTY_COMMENT; "blank_reply")]
    #[test_case("/reviews", Some(json!({ "verdict": "comment", "body": "", "comments": [] })), EMPTY_REVIEW; "empty_review")]
    #[test_case("/reviews", Some(json!({ "verdict": "approve", "body": "", "comments": [
        { "path": "a.rs", "line": 2, "side": "new", "start_line": null, "body": " " }
    ] })), EMPTY_COMMENT; "blank_line_comment")]
    #[test_case("/reviews", Some(json!({ "verdict": "approve", "body": "", "comments": [
        { "path": "a.rs", "line": 2, "side": "new", "start_line": 5, "body": TEXT }
    ] })), BACKWARD_RANGE; "backward_range")]
    #[test_case("/merge", Some(json!({ "method": "squash", "title": null, "message": null, "expected_head_sha": "" })), NO_HEAD; "merge_without_head")]
    fn an_empty_write_is_invalid_and_unsent(suffix: &str, sent: Option<Value>, error: &str) {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);

        let refused = send(&server, &token, Method::POST, &change_path(suffix), sent);

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "invalid");
        assert_eq!(body(&refused)["error"], error);
        assert_eq!(sent_since_connect(&recorder), NOT_SENT);
    }

    #[test_case("/comments", None; "no_body")]
    #[test_case("/comments", Some(json!({ "body": "x".repeat(COMMENT_BODY_LIMIT) })); "comment_past_its_limit")]
    #[test_case("/reviews", Some(json!({ "verdict": "comment", "body": "x".repeat(REVIEW_BODY_LIMIT), "comments": [] })); "review_past_its_limit")]
    fn a_missing_or_oversized_body_is_invalid(suffix: &str, sent: Option<Value>) {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);

        let refused = send(&server, &token, Method::POST, &change_path(suffix), sent);

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "invalid");
        assert_eq!(sent_since_connect(&recorder), NOT_SENT);
    }

    #[test]
    fn a_review_may_be_larger_than_a_comment() {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);
        let large = "x".repeat(COMMENT_BODY_LIMIT * 2);

        send(
            &server,
            &token,
            Method::POST,
            &change_path("/reviews"),
            Some(json!({ "verdict": "comment", "body": large, "comments": [] })),
        );

        assert_eq!(sent_since_connect(&recorder), [REVIEWS_URL]);
    }

    #[test]
    fn a_merge_github_refuses_as_not_mergeable_is_a_conflict() {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);
        recorder.reply(
            MERGE_URL,
            NOT_ALLOWED,
            &[],
            &json!({ "message": "Pull Request is not mergeable" }),
        );

        let refused = send(
            &server,
            &token,
            Method::POST,
            &change_path("/merge"),
            Some(
                json!({ "method": "squash", "title": null, "message": null, "expected_head_sha": HEAD }),
            ),
        );

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "conflict");
    }

    #[test]
    fn a_capability_the_service_lacks_is_unsupported_and_unsent() {
        let (server, recorder, token) = start();
        recorder.reply(
            JIRA_MYSELF_URL,
            OK,
            &[],
            &json!({ "accountId": "a1", "displayName": E2E_JIRA_NAME, "emailAddress": JIRA_EMAIL }),
        );
        assert_eq!(connect_jira(&server, &token).status, StatusCode::CREATED);
        let connected = recorder.sent().len();

        let refused = send(
            &server,
            &token,
            Method::PUT,
            &format!("{CHANGE_REQUESTS_PATH}/{NUMBER}/viewed?host={JIRA_SITE}&repo={REPO}"),
            Some(json!({ "paths": ["a.rs"], "viewed": true })),
        );

        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            refused.body
        );
        assert_eq!(
            body(&refused),
            json!({ "error": format!("Jira {NOT_OFFERED}"), "reason": "unsupported", "retry_at": null })
        );
        assert_eq!(recorder.sent().len(), connected);
    }

    #[test_case(Method::PATCH, "", json!({ "title": null, "body": null }), NO_EDIT; "edit_with_nothing")]
    #[test_case(Method::POST, "/labels", json!({ "add": [], "remove": [] }), NO_CHANGE; "no_labels")]
    #[test_case(Method::POST, "/update-branch", json!({ "method": "merge", "expected_head_sha": " " }), NO_EXPECTED_HEAD; "update_without_head")]
    fn an_empty_gap_write_is_invalid_and_unsent(
        method: Method,
        suffix: &str,
        sent: Value,
        error: &str,
    ) {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);

        let refused = send(&server, &token, method, &change_path(suffix), Some(sent));

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(body(&refused)["error"], error);
        assert_eq!(sent_since_connect(&recorder), NOT_SENT);
    }

    #[test]
    fn a_search_without_repositories_is_invalid_and_unsent() {
        let (server, recorder, token) = start();
        connect(&server, &token, TOKEN);

        let refused = send(
            &server,
            &token,
            Method::POST,
            &format!("{CHANGE_REQUEST_SEARCH_PATH}?host={HOST}"),
            Some(json!({ "repos": [] })),
        );

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "invalid");
        assert_eq!(sent_since_connect(&recorder), NOT_SENT);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_browser_fixtures_answer_every_route() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(E2E_FIXTURES);
        let server = TestServer::start_with_integrations(Arc::new(Fixtures::new(directory)));
        let token = server.device_token();
        assert_eq!(connect(&server, &token, TOKEN).status, StatusCode::CREATED);
        let thread = format!("/threads/{E2E_THREAD}");
        let calls = [
            (Method::GET, list_path(), None, StatusCode::OK),
            (
                Method::GET,
                format!("{REPOSITORY_PATH}?host={HOST}&repo={REPO}"),
                None,
                StatusCode::OK,
            ),
            (
                Method::GET,
                format!("{}&state=all&branch=feature", list_path()),
                None,
                StatusCode::OK,
            ),
            (Method::GET, change_path(""), None, StatusCode::OK),
            (Method::GET, change_path("/checks"), None, StatusCode::OK),
            (Method::GET, change_path("/files"), None, StatusCode::OK),
            (Method::GET, change_path("/threads"), None, StatusCode::OK),
            (
                Method::POST,
                change_path("/comments"),
                Some(json!({ "body": TEXT })),
                StatusCode::CREATED,
            ),
            (
                Method::POST,
                change_path(&format!("{thread}/replies")),
                Some(json!({ "body": TEXT })),
                StatusCode::CREATED,
            ),
            (
                Method::PUT,
                change_path(&format!("{thread}/resolved")),
                Some(json!({ "resolved": true })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change_path(&format!("{thread}/resolved")),
                Some(json!({ "resolved": false })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                change_path("/reviews"),
                Some(json!({ "verdict": "approve", "body": TEXT, "comments": [] })),
                StatusCode::CREATED,
            ),
            (
                Method::POST,
                change_path("/merge"),
                Some(
                    json!({ "method": "squash", "title": null, "message": null, "expected_head_sha": E2E_HEAD }),
                ),
                StatusCode::NO_CONTENT,
            ),
        ];

        let own_comment = format!("/comments/{E2E_OWN_COMMENT}");
        let own_line_comment = format!("/comments/{E2E_OWN_LINE_COMMENT}");
        let review_extras = [
            (
                Method::PATCH,
                change_path(""),
                Some(json!({ "title": TEXT, "body": null })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PATCH,
                change_path(&own_comment),
                Some(json!({ "body": TEXT })),
                StatusCode::OK,
            ),
            (
                Method::PATCH,
                change_path(&own_line_comment),
                Some(json!({ "body": TEXT })),
                StatusCode::OK,
            ),
            (
                Method::PATCH,
                change_path(&format!("/comments/{E2E_OTHERS_COMMENT}")),
                Some(json!({ "body": TEXT })),
                StatusCode::FORBIDDEN,
            ),
            (
                Method::DELETE,
                change_path(&own_comment),
                None,
                StatusCode::NO_CONTENT,
            ),
            (
                Method::DELETE,
                change_path(&own_line_comment),
                None,
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change_path("/reactions"),
                Some(json!({ "subject": null, "reaction": "rocket", "on": true })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change_path("/reactions"),
                Some(json!({ "subject": E2E_OTHERS_COMMENT, "reaction": "heart", "on": false })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                change_path("/reviewers"),
                Some(
                    json!({ "add": [{ "login": E2E_CANDIDATE, "team": false }], "remove": [{ "login": E2E_TEAM, "team": true }] }),
                ),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                change_path("/labels"),
                Some(json!({ "add": [E2E_LABEL], "remove": [E2E_LABEL] })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change_path("/viewed"),
                Some(json!({ "paths": [E2E_GREETING], "viewed": true })),
                StatusCode::NO_CONTENT,
            ),
        ];

        for (method, path, sent, status) in calls.into_iter().chain(review_extras) {
            let reply = send(&server, &token, method, &path, sent);
            assert_eq!(reply.status, status, "{path}: {}", reply.body);
        }
        let read = |path: &str| {
            let reply = send(&server, &token, Method::GET, path, None);
            assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
            body(&reply)
        };
        let detail = read(&change_path(""));
        assert!(detail["viewer"]["can_merge"].as_bool().unwrap(), "{detail}");
        assert_eq!(detail["reactions"][0]["reaction"], "thumbs_up");
        assert_eq!(detail["reviewers"][0]["login"], E2E_TEAM);
        assert!(detail["labels"][0]["color"].is_string(), "{detail}");
        let candidates = read(&format!("{}&query=", change_path("/reviewer-candidates")));
        assert!(
            candidates["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["login"] == E2E_CANDIDATE),
            "{candidates}"
        );
        let labels = read(&format!("{LABELS_PATH}?host={HOST}&repo={REPO}"));
        assert_eq!(labels["items"][0]["name"], E2E_LABEL);
        let viewed = read(&change_path("/viewed"));
        assert_eq!(
            viewed["items"],
            json!([
                { "path": E2E_MAIN, "state": "unviewed" },
                { "path": E2E_GREETING, "state": "unviewed" },
                { "path": E2E_LOGO, "state": "unviewed" },
            ])
        );
        let numbered = |number: u64, suffix: &str| {
            format!("{CHANGE_REQUESTS_PATH}/{number}{suffix}?host={HOST}&repo={REPO}")
        };
        let branch_actions = [
            (
                Method::POST,
                change_path("/update-branch"),
                Some(json!({ "method": "rebase", "expected_head_sha": E2E_HEAD })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change_path("/auto-merge"),
                Some(json!({ "method": "squash", "expected_head_sha": E2E_HEAD })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change_path("/auto-merge"),
                Some(json!({ "method": null, "expected_head_sha": E2E_HEAD })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::DELETE,
                format!(
                    "{}&expected_head_sha={E2E_CLOSED_HEAD}",
                    numbered(E2E_CLOSED, "/branch")
                ),
                None,
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                numbered(E2E_FROM_FORK, "/approve-workflows"),
                Some(json!({ "expected_head_sha": E2E_FORK_HEAD })),
                StatusCode::NO_CONTENT,
            ),
        ];
        for (method, path, sent, status) in branch_actions {
            let reply = send(&server, &token, method, &path, sent);
            assert_eq!(reply.status, status, "{path}: {}", reply.body);
        }
        let reverted = send(
            &server,
            &token,
            Method::POST,
            &numbered(E2E_MERGED, "/revert"),
            None,
        );
        assert_eq!(reverted.status, StatusCode::CREATED, "{}", reverted.body);
        assert_eq!(body(&reverted)["number"], E2E_REVERTING);
        let open = read(&change_path(""));
        assert!(open["behind_by"].as_u64().unwrap() > 0, "{open}");
        assert!(open["auto_merge_allowed"].as_bool().unwrap(), "{open}");
        assert!(
            open["viewer"]["can_update_branch"].as_bool().unwrap(),
            "{open}"
        );
        let closed = read(&numbered(E2E_CLOSED, ""));
        assert_eq!(closed["state"], "closed");
        assert!(
            closed["viewer"]["can_delete_branch"].as_bool().unwrap(),
            "{closed}"
        );
        let merged = read(&numbered(E2E_MERGED, ""));
        assert_eq!(merged["state"], "merged");
        assert!(merged["viewer"]["can_merge"].as_bool().unwrap(), "{merged}");
        assert_eq!(read(&numbered(E2E_REVERTING, ""))["state"], "open");
        let all = read(&format!("{}&state=all", list_path()));
        let numbers: Vec<u64> = all["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["number"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, [NUMBER, E2E_CLOSED, E2E_MERGED]);
        for number in [E2E_CLOSED, E2E_MERGED, E2E_REVERTING] {
            for suffix in ["/checks", "/files", "/threads"] {
                read(&numbered(number, suffix));
            }
        }
        let created = create(&server, &token, Some(new_change(NEW_HEAD, NEW_TITLE)));
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        let created = body(&created);
        assert_eq!(
            (&created["number"], &created["title"], &created["head_ref"]),
            (&json!(E2E_NEW_NUMBER), &json!(NEW_TITLE), &json!(NEW_HEAD))
        );
        let modified = body(&send(
            &server,
            &token,
            Method::GET,
            &format!("{}&path=src/main.rs", change_path("/file")),
            None,
        ));
        let added = body(&send(
            &server,
            &token,
            Method::GET,
            &format!("{}&path=src/greeting.rs", change_path("/file")),
            None,
        ));
        assert!(
            modified["old"].is_string() && modified["new"].is_string(),
            "{modified}"
        );
        assert!(
            added["old"].is_null() && added["new"].is_string(),
            "{added}"
        );
        let same = read(&change_path("/checkout-source"));
        assert_eq!(
            (
                &same["fetch_ref"],
                &same["head_sha"],
                &same["same_repository"]
            ),
            (&json!(E2E_PULL_HEAD), &json!(E2E_HEAD), &json!(true))
        );
        let fork = read(&numbered(E2E_FROM_FORK, "/checkout-source"));
        assert_eq!(
            fork,
            json!({
                "fetch_ref": E2E_FORK_PULL_HEAD, "head_ref": E2E_FORK_BRANCH,
                "head_sha": E2E_FORK_HEAD, "same_repository": false,
            })
        );
        let from_fork = read(&numbered(E2E_FROM_FORK, ""));
        assert_eq!(
            (
                &from_fork["number"],
                &from_fork["head_ref"],
                &from_fork["head_sha"]
            ),
            (
                &json!(E2E_FROM_FORK),
                &json!(E2E_FORK_BRANCH),
                &json!(E2E_FORK_HEAD)
            )
        );
        assert!(
            from_fork["viewer"]["can_approve_workflows"]
                .as_bool()
                .unwrap(),
            "{from_fork}"
        );
        let fork_files = read(&numbered(E2E_FROM_FORK, "/files"));
        assert_eq!(fork_files["items"][0]["path"], E2E_FORK_FILE);
        let fork_checks = read(&numbered(E2E_FROM_FORK, "/checks"));
        assert_eq!(fork_checks["items"][0]["conclusion"], "action_required");
        let fork_threads = read(&numbered(E2E_FROM_FORK, "/threads"));
        assert_eq!(fork_threads["items"], json!([]));
        let fork_viewed = read(&numbered(E2E_FROM_FORK, "/viewed"));
        assert_eq!(fork_viewed["items"][0]["path"], E2E_FORK_FILE);
        let fork_file = read(&format!(
            "{}&path={E2E_FORK_FILE}",
            numbered(E2E_FROM_FORK, "/file")
        ));
        assert!(
            fork_file["old"].is_string() && fork_file["new"].is_string(),
            "{fork_file}"
        );
        let search_path = format!("{CHANGE_REQUEST_SEARCH_PATH}?host={HOST}");
        let searched = |cursor: Option<&str>| {
            let reply = send(
                &server,
                &token,
                Method::POST,
                &search_path,
                Some(json!({ "repos": [REPO], "labels": [E2E_LABEL], "cursor": cursor })),
            );
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            body(&reply)
        };
        let first = searched(None);
        let cursor = first["cursor"].as_str().unwrap().to_owned();
        assert_eq!(first["entries"][0]["number"], E2E_REVERTING);
        let second = searched(Some(&cursor));
        assert_eq!(second["entries"][0]["number"], NUMBER);
        assert_eq!(second["entries"][0]["repo"], REPO);
        assert!(
            second["entries"][0]["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|label| label["name"] == E2E_LABEL),
            "{second}"
        );
        let stats = send(
            &server,
            &token,
            Method::POST,
            &format!("{CHANGE_REQUEST_STATS_PATH}?host={HOST}"),
            Some(json!({ "items": [{ "repo": REPO, "number": NUMBER }] })),
        );
        assert_eq!(stats.status, StatusCode::OK, "{}", stats.body);
        assert!(body(&stats)["items"][0]["additions"].as_u64().is_some());
        let github = body(&send(&server, &token, Method::GET, INTEGRATIONS_PATH, None))
            ["connections"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let listed = read(&format!("{REPOSITORIES_PATH}?connection={github}&query="));
        assert_eq!(listed["items"][0]["path"], REPO);
        let found = read(&format!(
            "{REPOSITORIES_PATH}?connection={github}&query=hello"
        ));
        assert_eq!(
            found["items"][0]["clone_urls"]["https"],
            format!("https://{HOST}/{REPO}.git")
        );
        let owners = read(&format!("{OWNERS_PATH}?connection={github}"));
        let logins: Vec<&str> = owners["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|owner| owner["login"].as_str().unwrap())
            .collect();
        assert_eq!(logins, [E2E_VIEWER, E2E_ORGANIZATION]);
        for owner in &owners["items"].as_array().unwrap().clone() {
            let made = send(
                &server,
                &token,
                Method::POST,
                &format!("{REPOSITORIES_PATH}?connection={github}"),
                Some(json!({ "owner": owner["id"], "name": E2E_NEW_REPOSITORY, "private": true })),
            );
            assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
            assert_eq!(
                body(&made)["path"],
                format!("{}/{E2E_NEW_REPOSITORY}", owner["login"].as_str().unwrap())
            );
        }
        let assigned = issues(&server, &token, &format!("connection={github}&repo={REPO}"));
        assert_eq!(assigned["items"][0]["key"], E2E_GITHUB_ISSUE);
        let issue = issue(&server, &token, E2E_GITHUB_ISSUE_PATH, &github);
        assert_eq!(issue["comments_list"].as_array().unwrap().len(), 1);

        let suggested = |query: &str| -> Vec<u64> {
            read(&format!(
                "{REFERENCES_PATH}?host={HOST}&repo={REPO}&sigil=%23&query={query}"
            ))["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["number"].as_u64().unwrap())
                .collect()
        };
        assert_eq!(
            suggested(&NUMBER.to_string()),
            [NUMBER, E2E_ISSUE_NUMBER, E2E_CLOSED, E2E_MERGED]
        );
        assert_eq!(
            suggested("greet"),
            [E2E_ISSUE_NUMBER, NUMBER, E2E_CLOSED, E2E_MERGED]
        );
        let mentions = read(&format!("{MENTIONS_PATH}?host={HOST}&repo={REPO}&query=gr"));
        assert_eq!(mentions["items"][1]["login"], E2E_CANDIDATE);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_browser_fixtures_answer_the_gitlab_routes() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(E2E_FIXTURES);
        let server = TestServer::start_with_integrations(Arc::new(Fixtures::new(directory)));
        let token = server.device_token();
        let made = send(
            &server,
            &token,
            Method::POST,
            CONNECTIONS_PATH,
            Some(json!({
                "integration": GITLAB, "host": GITLAB_HOST, "source": "token",
                "fields": { "token": TOKEN },
            })),
        );
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let made = body(&made);
        assert_eq!(made["account"]["login"], E2E_GITLAB_LOGIN);
        let gitlab = made["id"].as_str().unwrap().to_owned();
        let at =
            |path: &str, suffix: &str| format!("{path}{suffix}?host={GITLAB_HOST}&repo={REPO}");
        let change = |suffix: &str| at(&format!("{CHANGE_REQUESTS_PATH}/{NUMBER}"), suffix);
        let thread = format!("/threads/{E2E_GITLAB_THREAD}");
        let line_comment = json!({
            "path": E2E_MAIN, "line": 4, "side": "new", "start_line": null, "body": TEXT,
        });
        let calls = [
            (
                Method::GET,
                at(CHANGE_REQUESTS_PATH, ""),
                None,
                StatusCode::OK,
            ),
            (Method::GET, at(REPOSITORY_PATH, ""), None, StatusCode::OK),
            (Method::GET, change(""), None, StatusCode::OK),
            (Method::GET, change("/checks"), None, StatusCode::OK),
            (Method::GET, change("/files"), None, StatusCode::OK),
            (Method::GET, change("/threads"), None, StatusCode::OK),
            (
                Method::POST,
                at(CHANGE_REQUESTS_PATH, ""),
                Some(new_change(NEW_HEAD, NEW_TITLE)),
                StatusCode::CREATED,
            ),
            (
                Method::POST,
                change("/comments"),
                Some(json!({ "body": TEXT })),
                StatusCode::CREATED,
            ),
            (
                Method::POST,
                change(&format!("{thread}/replies")),
                Some(json!({ "body": TEXT })),
                StatusCode::CREATED,
            ),
            (
                Method::PUT,
                change(&format!("{thread}/resolved")),
                Some(json!({ "resolved": true })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                change("/reviews"),
                Some(json!({ "verdict": "approve", "body": TEXT, "comments": [line_comment] })),
                StatusCode::CREATED,
            ),
            (
                Method::POST,
                change("/merge"),
                Some(
                    json!({ "method": "merge", "title": null, "message": null, "expected_head_sha": E2E_HEAD }),
                ),
                StatusCode::NO_CONTENT,
            ),
        ];

        for (method, path, sent, status) in calls {
            let reply = send(&server, &token, method, &path, sent);
            assert_eq!(reply.status, status, "{path}: {}", reply.body);
        }
        let read = |path: &str| {
            let reply = send(&server, &token, Method::GET, path, None);
            assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
            body(&reply)
        };
        let detail = read(&change(""));
        assert!(detail["viewer"]["can_merge"].as_bool().unwrap(), "{detail}");
        assert_eq!(detail["merge_methods"], json!(["merge", "squash"]));
        assert_eq!(detail["comments_list"].as_array().unwrap().len(), 2);
        assert_eq!(detail["reactions"][0]["reaction"], "thumbs_up");
        let checks = read(&change("/checks"));
        assert_eq!(checks["items"].as_array().unwrap().len(), 3, "{checks}");
        let threads = read(&change("/threads"));
        assert_eq!(threads["items"][0]["id"], E2E_GITLAB_THREAD);
        let files = read(&change("/files"));
        assert!(files["items"][0]["revision"].is_string(), "{files}");
        let modified = read(&format!("{}&path={E2E_MAIN}", change("/file")));
        let added = read(&format!("{}&path={E2E_GREETING}", change("/file")));
        assert!(
            modified["old"].is_string() && modified["new"].is_string(),
            "{modified}"
        );
        assert!(
            added["old"].is_null() && added["new"].is_string(),
            "{added}"
        );
        let assigned = issues(&server, &token, &format!("connection={gitlab}&repo={REPO}"));
        assert_eq!(assigned["items"][0]["key"], E2E_GITHUB_ISSUE);
        let issue = issue(&server, &token, E2E_GITHUB_ISSUE_PATH, &gitlab);
        assert_eq!(issue["comments_list"].as_array().unwrap().len(), 1);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_browser_fixtures_answer_the_newer_gitlab_routes() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(E2E_FIXTURES);
        let server = TestServer::start_with_integrations(Arc::new(Fixtures::new(directory)));
        let token = server.device_token();
        let made = send(
            &server,
            &token,
            Method::POST,
            CONNECTIONS_PATH,
            Some(json!({
                "integration": GITLAB, "host": GITLAB_HOST, "source": "token",
                "fields": { "token": TOKEN },
            })),
        );
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let gitlab = body(&made)["id"].as_str().unwrap().to_owned();
        let at =
            |path: &str, suffix: &str| format!("{path}{suffix}?host={GITLAB_HOST}&repo={REPO}");
        let numbered =
            |number: u64, suffix: &str| at(&format!("{CHANGE_REQUESTS_PATH}/{number}"), suffix);
        let change = |suffix: &str| numbered(NUMBER, suffix);
        let own_note = format!("/comments/{E2E_GITLAB_OWN_NOTE}");
        let calls = [
            (
                Method::PATCH,
                change(""),
                Some(json!({ "title": TEXT, "body": TEXT })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PATCH,
                change(&own_note),
                Some(json!({ "body": TEXT })),
                StatusCode::OK,
            ),
            (
                Method::DELETE,
                change(&own_note),
                None,
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change("/reactions"),
                Some(json!({ "subject": null, "reaction": "rocket", "on": true })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change("/reactions"),
                Some(json!({ "subject": null, "reaction": "heart", "on": false })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                change("/reviewers"),
                Some(json!({
                    "add": [{ "login": E2E_GITLAB_MEMBER, "team": false }],
                    "remove": [{ "login": E2E_GITLAB_REVIEWER, "team": false }],
                })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                change("/labels"),
                Some(json!({ "add": [E2E_LABEL], "remove": [] })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change("/viewed"),
                Some(json!({ "paths": [E2E_GREETING], "viewed": true })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::POST,
                change("/update-branch"),
                Some(json!({ "method": "rebase", "expected_head_sha": E2E_HEAD })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::DELETE,
                format!(
                    "{}&expected_head_sha={E2E_GITLAB_MERGED_HEAD}",
                    numbered(E2E_GITLAB_MERGED, "/branch")
                ),
                None,
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change("/auto-merge"),
                Some(json!({ "method": "squash", "expected_head_sha": E2E_HEAD })),
                StatusCode::NO_CONTENT,
            ),
            (
                Method::PUT,
                change("/auto-merge"),
                Some(json!({ "method": null, "expected_head_sha": E2E_HEAD })),
                StatusCode::NO_CONTENT,
            ),
        ];
        for (method, path, sent, status) in calls {
            let reply = send(&server, &token, method, &path, sent);
            assert_eq!(reply.status, status, "{path}: {}", reply.body);
        }
        let read = |path: &str| {
            let reply = send(&server, &token, Method::GET, path, None);
            assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
            body(&reply)
        };
        let post = |path: &str, sent: Value| {
            let reply = send(&server, &token, Method::POST, path, Some(sent));
            assert!(reply.status.is_success(), "{path}: {}", reply.body);
            body(&reply)
        };
        let logins = |items: &Value| -> Vec<String> {
            items
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["login"].as_str().unwrap().to_owned())
                .collect()
        };

        let viewed = read(&change("/viewed"));
        assert_eq!(
            viewed["items"],
            json!([
                { "path": E2E_MAIN, "state": "unviewed" },
                { "path": E2E_GREETING, "state": "viewed" },
                { "path": E2E_LOGO, "state": "unviewed" },
            ])
        );
        let candidates = read(&format!("{}&query=", change("/reviewer-candidates")));
        assert_eq!(
            logins(&candidates["items"]),
            [E2E_GITLAB_REVIEWER, E2E_GITLAB_LOGIN, E2E_GITLAB_MEMBER]
        );
        let labels = read(&format!("{LABELS_PATH}?host={GITLAB_HOST}&repo={REPO}"));
        assert_eq!(labels["items"][0]["name"], E2E_LABEL);
        let source = read(&change("/checkout-source"));
        assert_eq!(
            (
                &source["fetch_ref"],
                &source["head_sha"],
                &source["same_repository"]
            ),
            (
                &json!(E2E_GITLAB_MERGE_HEAD),
                &json!(E2E_HEAD),
                &json!(true)
            )
        );

        let search_path = format!("{CHANGE_REQUEST_SEARCH_PATH}?host={GITLAB_HOST}");
        let search = |cursor: Option<&str>| {
            post(
                &search_path,
                json!({ "repos": [REPO], "labels": [E2E_LABEL], "limit": 1, "cursor": cursor }),
            )
        };
        let first = search(None);
        assert_eq!(first["entries"][0]["number"], NUMBER, "{first}");
        assert_eq!(first["entries"][0]["mergeable"], "clean");
        let second = search(first["cursor"].as_str());
        let entry = &second["entries"][0];
        assert_eq!(entry["number"], E2E_GITLAB_SEARCHED, "{second}");
        assert_eq!(
            (&entry["review_requested"], &entry["mergeable"]),
            (&json!(true), &json!("conflicted"))
        );
        let stats = post(
            &format!("{CHANGE_REQUEST_STATS_PATH}?host={GITLAB_HOST}"),
            json!({ "items": [{ "repo": REPO, "number": NUMBER }] }),
        );
        assert_eq!(
            (
                &stats["items"][0]["additions"],
                &stats["items"][0]["deletions"],
                &stats["items"][0]["changed_files"],
            ),
            (&json!(6), &json!(1), &json!(3))
        );

        let references = |sigil: &str, query: &str| {
            read(&format!(
                "{REFERENCES_PATH}?host={GITLAB_HOST}&repo={REPO}&sigil={}&query={query}",
                sigil.replace('#', "%23")
            ))
        };
        let issues = references("#", "");
        assert_eq!(
            (&issues["items"][0]["kind"], &issues["items"][0]["number"]),
            (&json!("issue"), &json!(E2E_GITLAB_ISSUE))
        );
        for query in [String::new(), NUMBER.to_string()] {
            let merge_requests = references("!", &query);
            let numbers: Vec<(u64, bool)> = merge_requests["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        item["number"].as_u64().unwrap(),
                        item["draft"].as_bool().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                numbers,
                [(NUMBER, false), (E2E_GITLAB_DRAFT, true)],
                "{query}"
            );
        }
        let mentions = read(&format!(
            "{MENTIONS_PATH}?host={GITLAB_HOST}&repo={REPO}&query="
        ));
        assert!(
            logins(&mentions["items"]).contains(&E2E_GITLAB_MEMBER.to_owned()),
            "{mentions}"
        );

        let listed = read(&format!("{REPOSITORIES_PATH}?connection={gitlab}&query="));
        assert_eq!(listed["items"][0]["path"], REPO);
        let owners = read(&format!("{OWNERS_PATH}?connection={gitlab}"));
        assert_eq!(
            logins(&owners["items"]),
            [E2E_GITLAB_LOGIN, E2E_ORGANIZATION, E2E_GITLAB_SUBGROUP]
        );
        let created = post(
            &format!("{REPOSITORIES_PATH}?connection={gitlab}"),
            json!({ "owner": owners["items"][0]["id"], "name": E2E_NEW_REPOSITORY, "private": true }),
        );
        assert_eq!(
            (&created["path"], &created["default_branch"]),
            (
                &json!(format!("{E2E_GITLAB_LOGIN}/{E2E_NEW_REPOSITORY}")),
                &Value::Null
            )
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_browser_fixtures_answer_the_jira_issue_routes() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(E2E_FIXTURES);
        let server = TestServer::start_with_integrations(Arc::new(Fixtures::new(directory)));
        let token = server.device_token();
        let made = connect_jira(&server, &token);
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let made = body(&made);
        assert_eq!(made["account"]["name"], E2E_JIRA_NAME);
        let jira = made["id"].as_str().unwrap();

        let assigned = issues(&server, &token, &format!("connection={jira}&query="));
        let detail = issue(&server, &token, E2E_JIRA_ISSUE, jira);

        let keys: Vec<&str> = assigned["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|issue| issue["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, [E2E_JIRA_ISSUE, E2E_JIRA_OTHER_ISSUE]);
        assert!(
            detail["body"].as_str().unwrap().contains(CODE_FENCE),
            "{detail}"
        );
        assert_eq!(detail["comments_list"].as_array().unwrap().len(), 1);
        let saved = fs::read_to_string(connections_path(&server.state_dir)).unwrap();
        assert!(
            saved.contains(JIRA_EMAIL) && !saved.contains(TOKEN),
            "{saved}"
        );
    }

    /// A change request is long, so the hub gzips it for a browser that
    /// accepts gzip.
    #[cfg(debug_assertions)]
    #[test]
    fn change_requests_are_gzipped() {
        let (server, token) = fixture_server();
        assert_eq!(connect(&server, &token, TOKEN).status, StatusCode::CREATED);
        let path = change_path("");

        let reply = server.send_raw(Some(server.origin()), Method::GET, &path, |request| {
            request.bearer_auth(&token).header(ACCEPT_ENCODING, GZIP)
        });

        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers[CONTENT_ENCODING], GZIP);
        let inflated: Value = serde_json::from_slice(&gunzip(&reply.body)).unwrap();
        assert_eq!(inflated, read(&server, &token, &path));
    }

    #[cfg(debug_assertions)]
    fn fixture_server() -> (TestServer, String) {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(E2E_FIXTURES);
        let server = TestServer::start_with_integrations(Arc::new(Fixtures::new(directory)));
        let token = server.device_token();
        (server, token)
    }

    #[cfg(debug_assertions)]
    fn connect_service(server: &TestServer, token: &str, integration: &str, host: &str) -> Reply {
        send(
            server,
            token,
            Method::POST,
            CONNECTIONS_PATH,
            Some(json!({
                "integration": integration, "host": host, "source": "token",
                "fields": { "token": TOKEN },
            })),
        )
    }

    /// The id of the connection made to `host` as `integration`.
    #[cfg(debug_assertions)]
    fn connected(server: &TestServer, token: &str, integration: &str, host: &str) -> String {
        let made = connect_service(server, token, integration, host);
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let made = body(&made);
        assert_eq!(made["account"]["login"], E2E_VIEWER);
        made["id"].as_str().unwrap().to_owned()
    }

    #[cfg(debug_assertions)]
    fn read(server: &TestServer, token: &str, path: &str) -> Value {
        let reply = send(server, token, Method::GET, path, None);
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
        body(&reply)
    }

    #[cfg(debug_assertions)]
    fn change_at(host: &str, suffix: &str) -> String {
        format!("{CHANGE_REQUESTS_PATH}/{NUMBER}{suffix}?host={host}&repo={REPO}")
    }

    #[cfg(debug_assertions)]
    #[test_case(FORGEJO, FORGEJO_HOST, Some(E2E_GITEA_RANGE_START), false, Some(E2E_GITHUB_ISSUE_PATH); "forgejo")]
    #[test_case(GITEA, GITEA_HOST, None, true, None; "gitea")]
    #[test_case(CODEBERG, CODEBERG_HOST, Some(E2E_GITEA_RANGE_START), false, None; "codeberg")]
    fn the_browser_fixtures_answer_the_gitea_routes(
        integration: &str,
        host: &str,
        range_start: Option<u64>,
        threads_answer: bool,
        issue_path: Option<&str>,
    ) {
        let (server, token) = fixture_server();
        let connection = connected(&server, &token, integration, host);
        let read = |path: &str| read(&server, &token, path);

        let repository = read(&format!("{REPOSITORY_PATH}?host={host}&repo={REPO}"));
        let listed = read(&format!("{CHANGE_REQUESTS_PATH}?host={host}&repo={REPO}"));
        let detail = read(&change_at(host, ""));
        let files = read(&change_at(host, "/files"));
        let main = read(&format!("{}&path={E2E_MAIN}", change_at(host, "/file")));
        let added = read(&format!("{}&path={E2E_GREETING}", change_at(host, "/file")));
        let threads = read(&change_at(host, "/threads"));

        assert_eq!(repository["default_branch"], DEFAULT_BRANCH, "{repository}");
        assert_eq!(listed["items"][0]["number"], NUMBER, "{listed}");
        assert!(detail["viewer"]["can_merge"].as_bool().unwrap(), "{detail}");
        assert_eq!(
            detail["merge_methods"],
            json!(["merge", "rebase", "squash"])
        );
        assert_eq!(detail["comments_list"].as_array().unwrap().len(), 1);
        assert_eq!(detail["reactions"][0]["reaction"], "thumbs_up");
        let paths: Vec<&str> = files["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, [E2E_GREETING, E2E_MAIN]);
        assert!(main["old"].is_string() && main["new"].is_string(), "{main}");
        assert!(
            added["old"].is_null() && added["new"].is_string(),
            "{added}"
        );
        let thread = &threads["items"][0];
        assert_eq!(
            (
                &thread["id"],
                &thread["line"],
                &thread["start_line"],
                &thread["can_reply"]
            ),
            (
                &json!(E2E_GITEA_THREAD),
                &json!(E2E_GITEA_LINE),
                &json!(range_start),
                &json!(threads_answer)
            ),
            "{threads}"
        );
        if let Some(issue_path) = issue_path {
            let assigned = issues(
                &server,
                &token,
                &format!("connection={connection}&repo={REPO}&query="),
            );
            let found = issue(&server, &token, issue_path, &connection);
            assert_eq!(assigned["items"][0]["key"], E2E_GITHUB_ISSUE, "{assigned}");
            assert_eq!(found["comments_list"].as_array().unwrap().len(), 1);
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_browser_fixtures_review_a_range_and_merge_on_forgejo() {
        let (server, token) = fixture_server();
        connected(&server, &token, FORGEJO, FORGEJO_HOST);
        let range_comment = json!({
            "path": E2E_MAIN, "line": E2E_GITEA_LINE, "side": "new",
            "start_line": E2E_GITEA_RANGE_START, "body": TEXT,
        });
        let calls = [
            (
                change_at(FORGEJO_HOST, "/reviews"),
                json!({ "verdict": "approve", "body": TEXT, "comments": [range_comment] }),
                StatusCode::CREATED,
            ),
            (
                change_at(FORGEJO_HOST, "/merge"),
                json!({ "method": "merge", "title": null, "message": null, "expected_head_sha": E2E_HEAD }),
                StatusCode::NO_CONTENT,
            ),
        ];

        for (path, sent, status) in calls {
            let reply = send(&server, &token, Method::POST, &path, Some(sent));
            assert_eq!(reply.status, status, "{path}: {}", reply.body);
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn the_browser_fixtures_approve_a_waiting_gitea_run() {
        let (server, token) = fixture_server();
        connected(&server, &token, GITEA, GITEA_HOST);

        let detail = read(&server, &token, &change_at(GITEA_HOST, ""));
        let checks = read(&server, &token, &change_at(GITEA_HOST, "/checks"));
        let approved = send(
            &server,
            &token,
            Method::POST,
            &change_at(GITEA_HOST, "/approve-workflows"),
            Some(json!({ "expected_head_sha": E2E_HEAD })),
        );

        assert!(
            detail["viewer"]["can_approve_workflows"].as_bool().unwrap(),
            "{detail}"
        );
        let waiting = &checks["items"][E2E_GITEA_STATUSES];
        assert_eq!(
            (&waiting["name"], &waiting["conclusion"]),
            (&json!(E2E_GITEA_WAITING_RUN), &json!("action_required")),
            "{checks}"
        );
        assert_eq!(approved.status, StatusCode::NO_CONTENT, "{}", approved.body);
    }

    #[cfg(debug_assertions)]
    #[test_case(FORGEJO, FORGEJO_HOST; "forgejo")]
    #[test_case(CODEBERG, CODEBERG_HOST; "codeberg")]
    fn the_browser_fixtures_serve_a_gitea_family_attachment(integration: &str, host: &str) {
        let (server, token) = fixture_server();
        connected(&server, &token, integration, host);
        let url = format!("https://{host}/attachments/{E2E_GITEA_ATTACHMENT}");
        let minted = send(
            &server,
            &token,
            Method::POST,
            TICKETS_PATH,
            Some(json!({
                "source": { "kind": "integration", "host": host, "repo": REPO },
                "urls": [url],
            })),
        );
        assert_eq!(minted.status, StatusCode::OK, "{}", minted.body);
        let ticket = body(&minted)["tickets"][&url].as_str().unwrap().to_owned();

        let fetched = server.send(Method::GET, &ticket, |request| request);

        assert_eq!(fetched.status, StatusCode::OK);
        assert_eq!(
            fetched
                .headers
                .get(CONTENT_TYPE)
                .and_then(|kind| kind.to_str().ok()),
            Some(PNG_TYPE)
        );
    }

    #[cfg(debug_assertions)]
    #[test_case(CODEBERG, FORGEJO_HOST, CODEBERG_ONLY; "codeberg_elsewhere")]
    #[test_case(FORGEJO, CODEBERG_HOST, CONNECT_AS_CODEBERG; "codeberg_as_forgejo")]
    #[test_case(GITEA, FORGEJO_HOST, RUNS_FORGEJO; "forgejo_as_gitea")]
    fn a_gitea_family_host_of_another_service_is_invalid(
        integration: &str,
        host: &str,
        error: &str,
    ) {
        let (server, token) = fixture_server();

        let refused = connect_service(&server, &token, integration, host);

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(
            body(&refused),
            json!({ "error": error, "reason": "invalid", "retry_at": null })
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_host_connected_as_forgejo_conflicts_as_gitea() {
        let (server, token) = fixture_server();
        connected(&server, &token, FORGEJO, FORGEJO_HOST);

        let refused = connect_service(&server, &token, GITEA, FORGEJO_HOST);

        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(
            body(&refused),
            json!({ "error": FORGEJO_HOST_TAKEN, "reason": "conflict", "retry_at": null })
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_codeberg_rate_limit_answers_when_to_retry() {
        let (server, token) = fixture_server();
        let connection = connected(&server, &token, CODEBERG, CODEBERG_HOST);

        let refused = send(
            &server,
            &token,
            Method::GET,
            &format!("{ISSUES_PATH}?connection={connection}&repo={REPO}&query="),
            None,
        );

        assert_eq!(
            refused.status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            refused.body
        );
        let refused = body(&refused);
        assert_eq!(refused["reason"], "rate_limited");
        assert!(refused["retry_at"].is_string(), "{refused}");
    }

    #[test]
    fn issues_of_an_unknown_connection_are_not_connected() {
        let (server, recorder, token) = start();

        let refused = send(
            &server,
            &token,
            Method::GET,
            &format!("{ISSUES_PATH}?connection=nothing&query="),
            None,
        );

        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "not_connected");
        assert!(recorder.sent().is_empty());
    }

    #[test_case(&format!("{ISSUES_PATH}?query="); "no_connection")]
    #[test_case(&format!("{ISSUES_PATH}/{ISSUE_KEY_PATH}"); "detail_without_connection")]
    fn an_issue_request_without_its_connection_is_invalid(path: &str) {
        let (server, _recorder, token) = start();

        let refused = send(&server, &token, Method::GET, path, None);

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(body(&refused)["reason"], "invalid");
    }

    #[test]
    fn github_issues_without_a_repo_are_invalid_and_unsent() {
        let (server, recorder, token) = start();
        let id = body(&connect(&server, &token, TOKEN))["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let refused = send(
            &server,
            &token,
            Method::GET,
            &format!("{ISSUES_PATH}?connection={id}&query="),
            None,
        );

        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
        assert_eq!(sent_since_connect(&recorder), NOT_SENT);
    }

    #[test]
    fn an_issue_key_arrives_decoded() {
        let (server, recorder, token) = start();
        let id = body(&connect(&server, &token, TOKEN))["id"]
            .as_str()
            .unwrap()
            .to_owned();

        issue(&server, &token, ISSUE_KEY_PATH, &id);

        assert_eq!(sent_since_connect(&recorder)[0], ISSUE_TWELVE_URL);
    }
}
