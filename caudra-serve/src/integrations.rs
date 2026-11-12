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
use axum::{Json, Router};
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

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(INTEGRATIONS_PATH, get(overview))
        .route(CONNECTIONS_PATH, post(connect))
        .route(CONNECTION_PATH, delete(disconnect))
        .route(CONNECTION_PROBE_PATH, post(probe))
        .route(REPOSITORY_PATH, get(repository))
        .route(
            CHANGE_REQUESTS_PATH,
            get(list)
                .post(create)
                .layer(DefaultBodyLimit::max(CREATE_BODY_LIMIT)),
        )
        .route(
            CHANGE_REQUEST_PATH,
            get(detail)
                .patch(edit)
                .layer(DefaultBodyLimit::max(CREATE_BODY_LIMIT)),
        )
        .route(CHECKS_PATH, get(checks))
        .route(FILES_PATH, get(files))
        .route(FILE_PATH, get(file))
        .route(THREADS_PATH, get(threads))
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
        .route(ISSUES_PATH, get(issues))
        .route(ISSUE_PATH, get(issue))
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
        .route(REVIEWER_CANDIDATES_PATH, get(reviewer_candidates))
        .route(
            REVIEWERS_PATH,
            post(set_reviewers).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(LABELS_PATH, get(label_candidates))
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
        .route(
            VIEWED_PATH,
            get(viewed)
                .put(set_viewed)
                .layer(DefaultBodyLimit::max(REVIEW_BODY_LIMIT)),
        )
        .route(CHECKOUT_SOURCE_PATH, get(checkout_source))
        .route(
            CHANGE_REQUEST_SEARCH_PATH,
            post(search).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(
            CHANGE_REQUEST_STATS_PATH,
            post(stats).layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(REFERENCES_PATH, get(references))
        .route(MENTIONS_PATH, get(mentions))
        .route(
            REPOSITORIES_PATH,
            get(repositories)
                .post(create_repository)
                .layer(DefaultBodyLimit::max(COMMENT_BODY_LIMIT)),
        )
        .route(OWNERS_PATH, get(owners))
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
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        BACKWARD_RANGE, CHANGE_REQUEST_SEARCH_PATH, CHANGE_REQUESTS_PATH, COMMENT_BODY_LIMIT,
        CONNECTIONS_PATH, EMPTY_COMMENT, EMPTY_REVIEW, INTEGRATIONS_PATH, ISSUES_PATH, NO_CHANGE,
        NO_EDIT, NO_EXPECTED_HEAD, NO_HEAD, REPOSITORY_PATH, REVIEW_BODY_LIMIT,
    };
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
    const E2E_HEAD: &str = "c0ffee0000000000000000000000000000000007";
    #[cfg(debug_assertions)]
    const E2E_THREAD: &str = "PRRT_kwDOhello0001";
    #[cfg(debug_assertions)]
    const E2E_GITHUB_ISSUE: &str = "octo/hello#3";
    #[cfg(debug_assertions)]
    const E2E_GITHUB_ISSUE_PATH: &str = "octo%2Fhello%233";
    #[cfg(debug_assertions)]
    const E2E_JIRA_ISSUE: &str = "ACME-1";
    #[cfg(debug_assertions)]
    const E2E_JIRA_OTHER_ISSUE: &str = "ACME-2";
    #[cfg(debug_assertions)]
    const E2E_JIRA_NAME: &str = "Ada Lovelace";
    #[cfg(debug_assertions)]
    const CODE_FENCE: &str = "```text";
    const JIRA: &str = "jira";
    const JIRA_SITE: &str = "acme.atlassian.net";
    const JIRA_EMAIL: &str = "ada@acme.example";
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
            "viewerCanUpdate": true, "viewerDidAuthor": false,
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
        connect(&server, &token, TOKEN);

        let refused = send(
            &server,
            &token,
            Method::PUT,
            &change_path("/viewed"),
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
            json!({ "error": format!("GitHub {NOT_OFFERED}"), "reason": "unsupported", "retry_at": null })
        );
        assert_eq!(sent_since_connect(&recorder), NOT_SENT);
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

        for (method, path, sent, status) in calls {
            let reply = send(&server, &token, method, &path, sent);
            assert_eq!(reply.status, status, "{path}: {}", reply.body);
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
        let github = body(&send(&server, &token, Method::GET, INTEGRATIONS_PATH, None))
            ["connections"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let assigned = issues(&server, &token, &format!("connection={github}&repo={REPO}"));
        assert_eq!(assigned["items"][0]["key"], E2E_GITHUB_ISSUE);
        let issue = issue(&server, &token, E2E_GITHUB_ISSUE_PATH, &github);
        assert_eq!(issue["comments_list"].as_array().unwrap().len(), 1);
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
