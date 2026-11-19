use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Value, json};
use test_case::test_case;
use url::Url;

use super::GitHub;
use super::branches::{
    AWAITS_APPROVAL, DEFAULT_BRANCH, HEAD_IS_BASE, HEAD_MOVED, NOT_MERGED, NOT_OPEN,
    SAME_REPOSITORY, STILL_OPEN,
};
use super::editing::{NOT_ON_PULL, NOT_OWN};
use super::issues::number_in;
use super::pulls::MAX_SIDE_BYTES;
use super::repositories::{NAME_TAKEN, UNKNOWN_OWNER};
use super::search::search_text;
use super::viewed::MARKS_PER_REQUEST;
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests, ViewedFiles,
};
use crate::connection::{Connection, Credential, Host, Secret};
use crate::integration::Integration;
use crate::issues::IssueTracker;
use crate::media::{Media, MediaRequest};
use crate::model::{
    AutoMergeChange, BranchUpdate, ChangeRequestEdit, ChangeRequestRef, ChangeRequestState,
    CheckConclusion, CheckStatus, CheckoutSource, ChecksSummary, DraftComment, FileStatus, Issue,
    Label, LabelChange, ListQuery, MergeMethod, MergeSubmission, Mergeable, NewChangeRequest,
    NewRepository, OwnerKind, Page, Participant, Reaction, ReactionChange, ReactionGroup, RepoRef,
    ReviewDecision, ReviewState, ReviewSubmission, ReviewVerdict, ReviewerChange, ReviewerOutcome,
    ReviewerTarget, SearchQuery, Side, StateFilter, TargetState, UpdateMethod, ViewedState,
};
use crate::repositories::Repositories;
use crate::testing::{CONNECTION_ID, Fake, TOKEN, TOKEN_FIELD, connection, fresh_for, http};
use crate::transport::Method;
use crate::{IntegrationError, Reason};

const PUBLIC: &str = "github.com";
const ENTERPRISE: &str = "ghe.example.com";
const ENTERPRISE_WITH_PORT: &str = "ghe.example.com:8443";
const PUBLIC_USER: &str = "https://api.github.com/user";
const ENTERPRISE_USER: &str = "https://ghe.example.com/api/v3/user";
const ENTERPRISE_PORT_USER: &str = "https://ghe.example.com:8443/api/v3/user";
const GRAPHQL: &str = "https://api.github.com/graphql";
const REPO: &str = "octo/hello";
const NUMBER: u64 = 7;
const PULL: &str = "https://api.github.com/repos/octo/hello/pulls/7";
const PULL_NODE: &str = "PR_node7";
const HEAD: &str = "headsha";
const BASE: &str = "basesha";
const MERGE_BASE: &str = "mergebasesha";
const COMPARE: &str =
    "https://api.github.com/repos/octo/hello/compare/basesha...headsha?per_page=1";
const CHECK_RUNS: &str =
    "https://api.github.com/repos/octo/hello/commits/headsha/check-runs?per_page=100&page=1";
const STATUSES: &str =
    "https://api.github.com/repos/octo/hello/commits/headsha/status?per_page=100";
const FILES_PAGE_ONE: &str =
    "https://api.github.com/repos/octo/hello/pulls/7/files?per_page=100&page=1";
const FILES_PAGE_TWO: &str =
    "https://api.github.com/repos/octo/hello/pulls/7/files?per_page=100&page=2";
const OLD_CONTENT: &str =
    "https://api.github.com/repos/octo/hello/contents/src/lib.rs?ref=mergebasesha";
const NEW_CONTENT: &str = "https://api.github.com/repos/octo/hello/contents/src/lib.rs?ref=headsha";
const CHANGED_PATH: &str = "src/lib.rs";
const RENAMED_FROM: &str = "src/old.rs";
const RENAMED_CONTENT: &str =
    "https://api.github.com/repos/octo/hello/contents/src/old.rs?ref=mergebasesha";
const ENTERPRISE_NEW_CONTENT: &str =
    "https://ghe.example.com/api/v3/repos/octo/hello/contents/src/lib.rs?ref=headsha";
const BLOB_SIZES: &str = "ChangeRequestBlobSizes";
const MERGE_BASE_EXPRESSION: &str = "mergebasesha:src/lib.rs";
const HEAD_EXPRESSION: &str = "headsha:src/lib.rs";
const OLD_SIZE: u64 = 2048;
const NEW_SIZE: u64 = 4096;
const PNG: &[u8] = b"\x89PNG bytes";
const RANGE: &str = "range";
const FIRST_BYTES: &str = "bytes=0-99";
const OLD_TEXT: &str = "fn old() {}\n";
const NEW_TEXT: &str = "fn new() {}\n";
const LOGIN: &str = "octo";
const NAME: &str = "Octo Cat";
const ETAG_HEADER: &str = "etag";
const ETAG_VALUE: &str = "\"v1\"";
const RETRY_AFTER: &str = "retry-after";
const RETRY_SECONDS: &str = "60";
const BEARER: &str = "Bearer";
const CURSOR: &str = "cursor-1";
const LIST: &str = "ChangeRequestList";
const DETAIL: &str = "ChangeRequestDetail";
const COMMENTS: &str = "ChangeRequestComments";
const THREADS: &str = "ChangeRequestThreads";
const REPLY: &str = "ChangeRequestReply";
const RESOLVE: &str = "ChangeRequestResolve";
const UNRESOLVE: &str = "ChangeRequestUnresolve";
const READY: &str = "ChangeRequestReady";
const ISSUE_COMMENTS: &str = "https://api.github.com/repos/octo/hello/issues/7/comments";
const REVIEWS: &str = "https://api.github.com/repos/octo/hello/pulls/7/reviews";
const MERGE: &str = "https://api.github.com/repos/octo/hello/pulls/7/merge";
const THREAD: &str = "PRRT_thread1";
const COMMENT_NODE: &str = "IC_comment1";
const REVIEW_NODE: &str = "PRR_review1";
const TEXT: &str = "Thanks, fixed";
const WHEN: &str = "2026-01-02T03:04:05Z";
const CREATE_PULLS: &str = "https://api.github.com/repos/octo/hello/pulls";
const SUMMARY: &str = "ChangeRequestSummary";
const NEW_HEAD: &str = "feature2";
const NEW_BASE: &str = "main";
const NEW_TITLE: &str = "Add a farewell";
const NEW_NUMBER: u64 = 8;
const UNPROCESSABLE: u16 = 422;
const SELF_APPROVAL: &str = "Review Can not approve your own pull request";
const ALREADY_EXISTS: &str = "A pull request already exists for octo:feature2.";
const NO_COMMITS: &str = "No commits between main and feature2";
const REPO_ISSUES: &str = "https://api.github.com/repos/octo/hello/issues";
const ISSUE_THREE: &str = "https://api.github.com/repos/octo/hello/issues/3";
const ISSUE_SEVEN: &str = "https://api.github.com/repos/octo/hello/issues/7";
const ISSUE_THREE_COMMENTS: &str =
    "https://api.github.com/repos/octo/hello/issues/3/comments?per_page=100";
const SEARCH_ISSUES: &str = "https://api.github.com/search/issues";
const REPO_URL: &str = "https://api.github.com/repos/octo/hello";
const OTHER_REPO_URL: &str = "https://api.github.com/repos/octo/other";
const OK: u16 = 200;
const CREATED: u16 = 201;
const NUL: u8 = 0;
const SPARE: usize = 1;
const NOT_FOUND_STATUS: u16 = 404;
const SUBJECT: &str = "ChangeRequestSubject";
const EDIT_ISSUE_COMMENT: &str = "ChangeRequestEditIssueComment";
const EDIT_REVIEW_COMMENT: &str = "ChangeRequestEditReviewComment";
const DELETE_ISSUE_COMMENT: &str = "ChangeRequestDeleteIssueComment";
const DELETE_REVIEW_COMMENT: &str = "ChangeRequestDeleteReviewComment";
const ADD_REACTION: &str = "ChangeRequestAddReaction";
const REMOVE_REACTION: &str = "ChangeRequestRemoveReaction";
const CANDIDATES: &str = "ChangeRequestReviewerCandidates";
const LABELS: &str = "ChangeRequestLabels";
const VIEWED_FILES: &str = "ChangeRequestViewedFiles";
const MARK_VIEWED: &str = "ChangeRequestMarkViewed";
const MARK_FIELD: &str = "markFileAsViewed";
const UNMARK_FIELD: &str = "unmarkFileAsViewed";
const REVIEW_COMMENT_NODE: &str = "PRRC_comment1";
const REQUESTED_REVIEWERS: &str =
    "https://api.github.com/repos/octo/hello/pulls/7/requested_reviewers";
const ISSUE_LABELS: &str = "https://api.github.com/repos/octo/hello/issues/7/labels";
const SPACED_LABEL: &str = "good first issue";
const SPACED_LABEL_URL: &str =
    "https://api.github.com/repos/octo/hello/issues/7/labels/good%20first%20issue";
const BUG_LABEL_URL: &str = "https://api.github.com/repos/octo/hello/issues/7/labels/bug";
const AUTHOR: &str = "linus";
const REVIEWER: &str = "grace";
const OTHER_REVIEWER: &str = "ada";
const TEAM: &str = "octo/core";
const TEAM_SLUG: &str = "core";
const BUG: &str = "bug";
const BUG_COLOR: &str = "d73a4a";
const BLOB: &str = "blobsha";
const VIEWED_PAGES: usize = 5;
const BRANCH_STATE: &str = "ChangeRequestBranchState";
const UPDATE_BRANCH: &str = "ChangeRequestUpdateBranch";
const DELETE_BRANCH: &str = "ChangeRequestDeleteBranch";
const ENABLE_AUTO_MERGE: &str = "ChangeRequestEnableAutoMerge";
const DISABLE_AUTO_MERGE: &str = "ChangeRequestDisableAutoMerge";
const REVERT: &str = "ChangeRequestRevert";
const PULL_HEAD: &str = "refs/pull/7/head";
const HEAD_BRANCH: &str = "feature";
const HEAD_REPOSITORY_NODE: &str = "R_head";
const MOVED: &str = "movedsha";
const NO_OBJECT: &str = "0000000000000000000000000000000000000000";
const FORK_OWNER: &str = "grace";
const WAITING_RUNS: &str = "https://api.github.com/repos/octo/hello/actions/runs?head_sha=headsha&event=pull_request&status=action_required&per_page=100";
const RUN_ONE: &str = "https://api.github.com/repos/octo/hello/actions/runs/1";
const RUN_TWO: &str = "https://api.github.com/repos/octo/hello/actions/runs/2";
const APPROVE_ONE: &str = "https://api.github.com/repos/octo/hello/actions/runs/1/approve";
const APPROVE_TWO: &str = "https://api.github.com/repos/octo/hello/actions/runs/2/approve";
const WORKFLOW: &str = "ci";
const ACTION_REQUIRED: &str = "action_required";
const CANDIDATE_PAGE: usize = 100;
const OTHER_REPO: &str = "octo/other";
const NESTED_REPO: &str = "group/sub/hello";
/// Each coverage test names its own repository, since coverage is kept for
/// the whole process.
const UNINDEXED_REPO: &str = "octo/unindexed";
const EMPTY_REPO: &str = "octo/empty";
const MISSING_REPO: &str = "octo/missing";
const SEARCH: &str = "ChangeRequestSearch";
const COVERAGE: &str = "ChangeRequestCoverage";
const REPOSITORY_PULLS: &str = "ChangeRequestRepositoryPulls";
const STATS: &str = "ChangeRequestStats";
const REPOSITORY_LIST: &str = "RepositoryList";
const REPOSITORY_SEARCH: &str = "RepositorySearch";
const REPOSITORY_OWNERS: &str = "RepositoryOwners";
const USER_REPOS: &str = "https://api.github.com/user/repos";
const ORG_REPOS: &str = "https://api.github.com/orgs/octo/repos";
const NEW_REPOSITORY: &str = "new";

fn fake() -> Arc<Fake> {
    Arc::new(Fake::default())
}

fn change() -> ChangeRequestRef {
    ChangeRequestRef {
        repo: RepoRef::parse(REPO).unwrap(),
        number: NUMBER,
    }
}

fn user() -> Value {
    json!({ "login": LOGIN, "name": NAME, "html_url": "https://github.com/octo" })
}

fn person() -> Value {
    json!({ "login": LOGIN, "url": "https://github.com/octo", "name": NAME })
}

fn page_info(next: Option<&str>) -> Value {
    json!({ "hasNextPage": next.is_some(), "endCursor": next })
}

fn summary(rollup: &str) -> Value {
    json!({
        "number": NUMBER, "title": "Add a thing", "url": "https://github.com/octo/hello/pull/7",
        "state": "OPEN", "isDraft": false, "author": person(),
        "headRefName": "feature", "headRefOid": HEAD, "baseRefName": "main",
        "createdAt": WHEN, "updatedAt": WHEN, "comments": { "totalCount": 2 },
        "reviewDecision": "APPROVED", "additions": 3, "deletions": 1, "changedFiles": 1,
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": rollup } } }] },
    })
}

fn comment(id: &str) -> Value {
    json!({
        "id": id, "author": person(), "body": "Looks good", "createdAt": WHEN, "updatedAt": WHEN, "url": null,
        "viewerDidAuthor": true, "viewerCanUpdate": true, "viewerCanDelete": true, "reactionGroups": [],
    })
}

fn detail(merge_state: &str, comments_next: Option<&str>) -> Value {
    let mut pull = summary("SUCCESS");
    let extra = json!({
        "body": "Body", "locked": false, "mergeStateStatus": merge_state,
        "viewerCanUpdate": true, "viewerCanUpdateBranch": true, "viewerDidAuthor": false,
        "conversation": { "pageInfo": page_info(comments_next), "nodes": [comment("c1")] },
        "reviews": { "pageInfo": page_info(None), "nodes": [
            { "id": "r1", "author": person(), "state": "APPROVED", "body": "", "submittedAt": WHEN }
        ] },
    });
    pull.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({ "data": { "repository": { "viewerPermission": "WRITE", "pullRequest": pull } } })
}

fn pull() -> Value {
    json!({ "node_id": PULL_NODE, "head": { "sha": HEAD }, "base": { "sha": BASE } })
}

fn pull_file(name: &str, status: &str, patch: Option<&str>, changes: u64) -> Value {
    json!({
        "filename": name, "previous_filename": null, "status": status,
        "additions": changes, "deletions": 0, "changes": changes, "patch": patch,
    })
}

fn blob_sizes(old: Option<u64>, new: Option<u64>) -> Value {
    let blob = |size: Option<u64>| size.map(|size| json!({ "byteSize": size }));
    json!({ "data": { "repository": { "old": blob(old), "new": blob(new) } } })
}

fn revisions_setup(fake: &Fake, file: Value) {
    fake.json(FILES_PAGE_ONE, &json!([file]));
    fake.json(PULL, &pull());
    fake.json(
        COMPARE,
        &json!({ "merge_base_commit": { "sha": MERGE_BASE } }),
    );
}

#[test_case(PUBLIC, PUBLIC_USER; "github_com")]
#[test_case(ENTERPRISE, ENTERPRISE_USER; "enterprise")]
#[test_case(ENTERPRISE_WITH_PORT, ENTERPRISE_PORT_USER; "enterprise_with_port")]
fn the_token_goes_only_to_its_own_hosts_api(host: &str, url: &str) {
    let fake = fake();
    fake.json(url, &user());

    let account = GitHub.probe(&connection(&fake, host)).unwrap();

    assert_eq!(account.login, LOGIN);
    assert_eq!(account.name.as_deref(), Some(NAME));
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, url);
    assert_eq!(
        sent[0].authorization.as_deref(),
        Some(format!("{BEARER} {TOKEN}").as_str())
    );
}

#[test]
fn a_connection_without_a_token_sends_nothing() {
    let fake = fake();
    let connection = Connection::new(
        CONNECTION_ID.to_owned(),
        Host::parse(PUBLIC).unwrap(),
        Credential::default(),
        http(&fake),
        fresh_for(Duration::ZERO),
    );

    assert!(matches!(
        GitHub.probe(&connection),
        Err(IntegrationError::Unauthorized(_))
    ));
    assert!(fake.sent().is_empty());
}

#[test_case(401, &[], "unauthorized"; "unauthorized")]
#[test_case(403, &[], "forbidden"; "forbidden")]
#[test_case(404, &[], "not_found"; "not_found")]
#[test_case(500, &[], "unreachable"; "server_error")]
#[test_case(429, &[(RETRY_AFTER, RETRY_SECONDS)], "rate_limited"; "too_many_requests")]
#[test_case(403, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "4102444800")], "rate_limited"; "rate_limit_spent")]
fn a_refusal_keeps_its_reason(status: u16, headers: &[(&str, &str)], reason: &str) {
    let fake = fake();
    fake.reply(
        PUBLIC_USER,
        status,
        headers,
        br#"{"message":"no"}"#.to_vec(),
    );

    let error = GitHub.probe(&connection(&fake, PUBLIC)).unwrap_err();

    assert_eq!(serde_json::to_value(error.reason()).unwrap(), reason);
    assert_eq!(
        error
            .retry_at()
            .is_some_and(|retry_at| retry_at > Timestamp::now()),
        reason == "rate_limited"
    );
}

#[test]
fn a_stale_read_is_revalidated_by_its_etag() {
    let fake = fake();
    fake.reply(
        PUBLIC_USER,
        OK,
        &[(ETAG_HEADER, ETAG_VALUE)],
        user().to_string().into_bytes(),
    );
    let connection = connection(&fake, PUBLIC);

    GitHub.probe(&connection).unwrap();
    let again = GitHub.probe(&connection).unwrap();

    assert_eq!(again.login, LOGIN);
    let sent = fake.sent();
    assert_eq!(sent[0].if_none_match, None);
    assert_eq!(sent[1].if_none_match.as_deref(), Some(ETAG_VALUE));
}

#[test]
fn a_fresh_read_is_not_sent_again() {
    let fake = fake();
    fake.json(PUBLIC_USER, &user());
    let connection = Connection::new(
        CONNECTION_ID.to_owned(),
        Host::parse(PUBLIC).unwrap(),
        Credential::new([(TOKEN_FIELD.to_owned(), Secret::new(TOKEN.to_owned()))].into()),
        http(&fake),
        fresh_for(Duration::MAX),
    );

    GitHub.probe(&connection).unwrap();
    GitHub.probe(&connection).unwrap();

    assert_eq!(fake.sent().len(), 1);
}

#[test]
fn a_list_maps_each_pull_request_and_the_next_cursor() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        LIST,
        &json!({ "data": { "repository": { "pullRequests": {
            "pageInfo": page_info(Some(CURSOR)), "nodes": [summary("FAILURE")],
        } } } }),
    );
    let query = ListQuery {
        state: StateFilter::All,
        branch: None,
        cursor: None,
    };

    let page = GitHub
        .list(
            &connection(&fake, PUBLIC),
            &RepoRef::parse(REPO).unwrap(),
            &query,
        )
        .unwrap();

    assert_eq!(page.next_cursor.as_deref(), Some(CURSOR));
    let item = &page.items[0];
    assert_eq!(item.number, NUMBER);
    assert_eq!(item.state, ChangeRequestState::Open);
    assert_eq!(item.head_sha, HEAD);
    assert_eq!(item.checks, Some(ChecksSummary::Failure));
    assert_eq!(item.review_decision, Some(ReviewDecision::Approved));
    assert_eq!(item.comments, 2);
}

#[test]
fn a_repository_github_does_not_show_is_not_found() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        LIST,
        &json!({ "data": { "repository": null }, "errors": [
            { "type": "NOT_FOUND", "message": "Could not resolve to a Repository" }
        ] }),
    );

    let listed = GitHub.list(
        &connection(&fake, PUBLIC),
        &RepoRef::parse(REPO).unwrap(),
        &ListQuery::default(),
    );

    assert!(matches!(listed, Err(IntegrationError::NotFound(_))));
}

#[test_case("CLEAN", Mergeable::Clean; "clean")]
#[test_case("UNSTABLE", Mergeable::Clean; "unstable")]
#[test_case("HAS_HOOKS", Mergeable::Clean; "has_hooks")]
#[test_case("BLOCKED", Mergeable::Blocked; "blocked")]
#[test_case("DRAFT", Mergeable::Blocked; "draft")]
#[test_case("DIRTY", Mergeable::Conflicted; "dirty")]
#[test_case("BEHIND", Mergeable::Behind; "behind")]
#[test_case("UNKNOWN", Mergeable::Unknown; "unknown")]
#[test_case("SOMETHING_NEW", Mergeable::Unknown; "unheard_of")]
fn the_merge_state_maps_to_mergeable(state: &str, mergeable: Mergeable) {
    let fake = fake();
    fake.operation(GRAPHQL, DETAIL, &detail(state, None));

    let detail = GitHub.get(&connection(&fake, PUBLIC), &change()).unwrap();

    assert_eq!(detail.mergeable, mergeable);
    assert!(detail.permissions.merge);
}

#[test]
fn the_detail_pages_through_every_comment() {
    let fake = fake();
    fake.operation(GRAPHQL, DETAIL, &detail("CLEAN", Some(CURSOR)));
    fake.operation(
        GRAPHQL,
        COMMENTS,
        &json!({ "data": { "repository": { "pullRequest": { "conversation": {
            "pageInfo": page_info(None), "nodes": [comment("c2")],
        } } } } }),
    );

    let detail = GitHub.get(&connection(&fake, PUBLIC), &change()).unwrap();

    let ids: Vec<&str> = detail
        .comments_list
        .iter()
        .map(|comment| comment.id.as_str())
        .collect();
    assert_eq!(ids, ["c1", "c2"]);
    assert_eq!(detail.reviews.len(), 1);
}

#[test]
fn checks_merge_check_runs_and_commit_statuses() {
    let fake = fake();
    fake.json(PULL, &pull());
    fake.json(
        CHECK_RUNS,
        &json!({ "total_count": 1, "check_runs": [{
            "name": "build", "status": "completed", "conclusion": "failure",
            "html_url": "https://github.com/octo/hello/runs/1", "details_url": null,
            "started_at": WHEN, "completed_at": WHEN,
            "output": { "title": "2 tests failed", "summary": null },
        }] }),
    );
    fake.json(
        STATUSES,
        &json!({ "statuses": [{
            "context": "ci/legacy", "state": "pending", "target_url": null,
            "description": "", "created_at": WHEN, "updated_at": WHEN,
        }] }),
    );

    let checks = GitHub
        .checks(&connection(&fake, PUBLIC), &change())
        .unwrap();

    assert_eq!(checks.tested_sha.as_deref(), Some(HEAD));
    let checks = checks.items;
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].conclusion, Some(CheckConclusion::Failure));
    assert_eq!(checks[0].summary.as_deref(), Some("2 tests failed"));
    assert_eq!(checks[1].name, "ci/legacy");
    assert_eq!(checks[1].status, CheckStatus::InProgress);
    assert_eq!(checks[1].conclusion, None);
    assert_eq!(checks[1].completed_at, None);
}

#[test]
fn files_page_until_a_short_page() {
    let fake = fake();
    let full: Vec<Value> = (0..100)
        .map(|index| pull_file(&format!("f{index}"), "modified", Some("@@"), 1))
        .collect();
    fake.json(FILES_PAGE_ONE, &Value::Array(full));
    fake.json(
        FILES_PAGE_TWO,
        &json!([pull_file("logo.png", "added", None, 0)]),
    );

    let files = GitHub.files(&connection(&fake, PUBLIC), &change()).unwrap();

    assert_eq!(files.items.len(), 101);
    assert!(!files.truncated);
    let last = files.items.last().unwrap();
    assert!(last.binary);
    assert_eq!(last.status, FileStatus::Added);
}

#[test]
fn revisions_read_the_merge_base_and_the_head() {
    let fake = fake();
    revisions_setup(&fake, pull_file(CHANGED_PATH, "modified", Some("@@"), 2));
    fake.reply(OLD_CONTENT, OK, &[], OLD_TEXT.as_bytes().to_vec());
    fake.reply(NEW_CONTENT, OK, &[], NEW_TEXT.as_bytes().to_vec());

    let revisions = GitHub
        .file_revisions(&connection(&fake, PUBLIC), &change(), CHANGED_PATH)
        .unwrap();

    assert_eq!(revisions.old.as_deref(), Some(OLD_TEXT));
    assert_eq!(revisions.new.as_deref(), Some(NEW_TEXT));
    assert!(!revisions.binary && !revisions.too_large);
    assert_eq!(
        (revisions.old_size, revisions.new_size),
        (Some(OLD_TEXT.len() as u64), Some(NEW_TEXT.len() as u64))
    );
    assert!(
        fake.sent()
            .iter()
            .all(|sent| sent.operation.as_deref() != Some(BLOB_SIZES)),
        "a read side needs no blob"
    );
}

#[test_case(vec![b'a'; MAX_SIDE_BYTES + SPARE], false, true; "past_the_cap")]
#[test_case(vec![b'a', NUL, b'b'], true, false; "binary")]
fn a_side_that_cannot_be_shown_hides_both(new: Vec<u8>, binary: bool, too_large: bool) {
    let fake = fake();
    revisions_setup(&fake, pull_file(CHANGED_PATH, "modified", Some("@@"), 2));
    fake.reply(OLD_CONTENT, OK, &[], OLD_TEXT.as_bytes().to_vec());
    let new_size = new.len() as u64;
    fake.reply(NEW_CONTENT, OK, &[], new);
    fake.operation(GRAPHQL, BLOB_SIZES, &blob_sizes(None, Some(new_size)));

    let revisions = GitHub
        .file_revisions(&connection(&fake, PUBLIC), &change(), CHANGED_PATH)
        .unwrap();

    assert_eq!((revisions.binary, revisions.too_large), (binary, too_large));
    assert_eq!((revisions.old, revisions.new), (None, None));
    assert_eq!(
        (revisions.old_size, revisions.new_size),
        (Some(OLD_TEXT.len() as u64), Some(new_size))
    );
}

#[test_case("modified", Some((MERGE_BASE_EXPRESSION, OLD_SIZE)), Some((HEAD_EXPRESSION, NEW_SIZE)); "modified")]
#[test_case("added", None, Some((HEAD_EXPRESSION, NEW_SIZE)); "added")]
#[test_case("removed", Some((MERGE_BASE_EXPRESSION, OLD_SIZE)), None; "removed")]
fn a_binary_file_is_sized_from_its_blobs_unread(
    status: &str,
    old: Option<(&str, u64)>,
    new: Option<(&str, u64)>,
) {
    let fake = fake();
    revisions_setup(&fake, pull_file(CHANGED_PATH, status, None, 0));
    fake.operation(
        GRAPHQL,
        BLOB_SIZES,
        &blob_sizes(old.map(|(_, size)| size), new.map(|(_, size)| size)),
    );

    let revisions = GitHub
        .file_revisions(&connection(&fake, PUBLIC), &change(), CHANGED_PATH)
        .unwrap();

    assert!(revisions.binary);
    assert_eq!(
        (revisions.old_size, revisions.new_size),
        (old.map(|(_, size)| size), new.map(|(_, size)| size))
    );
    let sent = fake.sent();
    assert!(
        sent.iter()
            .all(|sent| ![OLD_CONTENT, NEW_CONTENT].contains(&sent.url.as_str())),
        "{sent:?}"
    );
    let query = sent
        .iter()
        .find(|sent| sent.operation.as_deref() == Some(BLOB_SIZES))
        .unwrap();
    let variables = &query.body.as_ref().unwrap()["variables"];
    assert_eq!(
        (&variables["old"], &variables["withOld"]),
        (
            &json!(old.map(|(expression, _)| expression)),
            &json!(old.is_some())
        )
    );
    assert_eq!(
        (&variables["new"], &variables["withNew"]),
        (
            &json!(new.map(|(expression, _)| expression)),
            &json!(new.is_some())
        )
    );
}

#[test]
fn a_size_github_cannot_tell_is_unknown() {
    let fake = fake();
    revisions_setup(&fake, pull_file(CHANGED_PATH, "modified", None, 0));

    let revisions = GitHub
        .file_revisions(&connection(&fake, PUBLIC), &change(), CHANGED_PATH)
        .unwrap();

    assert!(revisions.binary);
    assert_eq!((revisions.old_size, revisions.new_size), (None, None));
}

#[test_case("modified", None, Side::Old, Some(OLD_CONTENT); "old_at_the_merge_base")]
#[test_case("modified", None, Side::New, Some(NEW_CONTENT); "new_at_the_head")]
#[test_case("renamed", Some(RENAMED_FROM), Side::Old, Some(RENAMED_CONTENT); "old_under_its_earlier_path")]
#[test_case("renamed", Some(RENAMED_FROM), Side::New, Some(NEW_CONTENT); "renamed_new_at_the_head")]
#[test_case("added", None, Side::Old, None; "added_has_no_old")]
#[test_case("removed", None, Side::New, None; "removed_has_no_new")]
fn revision_media_reads_each_side_through_the_api(
    status: &str,
    previous: Option<&str>,
    side: Side,
    url: Option<&str>,
) {
    let fake = fake();
    let mut file = pull_file(CHANGED_PATH, status, None, 0);
    file["previous_filename"] = json!(previous);
    revisions_setup(&fake, file);

    let media = GitHub
        .revision_media(&connection(&fake, PUBLIC), &change(), CHANGED_PATH, side)
        .unwrap();

    assert_eq!(
        media
            .as_ref()
            .map(|media| (media.url.as_str(), media.credentialed)),
        url.map(|url| (url, true))
    );
}

#[test_case("src/other.rs", Reason::NotFound; "not_changed")]
#[test_case("../src/lib.rs", Reason::Invalid; "outside_the_repository")]
fn revision_media_refuses_a_file_the_pull_request_does_not_change(path: &str, reason: Reason) {
    let fake = fake();
    revisions_setup(&fake, pull_file(CHANGED_PATH, "modified", None, 0));

    let refused = GitHub
        .revision_media(&connection(&fake, PUBLIC), &change(), path, Side::New)
        .unwrap_err();

    assert_eq!(refused.reason(), reason);
}

#[test_case(PUBLIC, NEW_CONTENT; "github_com")]
#[test_case(ENTERPRISE, ENTERPRISE_NEW_CONTENT; "enterprise")]
fn a_revision_streams_raw_from_the_api_with_the_token(host: &str, url: &str) {
    let fake = fake();
    fake.reply(url, OK, &[], PNG.to_vec());
    let connection = connection(&fake, host);
    let media = MediaRequest {
        url: Url::parse(url).unwrap(),
        credentialed: true,
    };
    let range = [(RANGE, FIRST_BYTES.to_owned())];

    let response = GitHub
        .fetch_media(&connection, &change().repo, media, &range)
        .unwrap();

    assert_eq!(response.status, OK);
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, url);
    assert_eq!(
        sent[0].authorization.as_deref(),
        Some(format!("{BEARER} {TOKEN}").as_str())
    );
    assert_eq!(sent[0].forwarded, range);
}

#[test]
fn an_added_file_has_no_old_side() {
    let fake = fake();
    revisions_setup(&fake, pull_file(CHANGED_PATH, "added", Some("@@"), 1));
    fake.reply(NEW_CONTENT, OK, &[], NEW_TEXT.as_bytes().to_vec());

    let revisions = GitHub
        .file_revisions(&connection(&fake, PUBLIC), &change(), CHANGED_PATH)
        .unwrap();

    assert_eq!(revisions.old, None);
    assert_eq!(revisions.new.as_deref(), Some(NEW_TEXT));
}

#[test_case("../etc/passwd"; "traversal")]
#[test_case("src//lib.rs"; "empty_component")]
#[test_case(""; "empty")]
fn a_path_outside_the_repository_is_refused_unsent(path: &str) {
    let fake = fake();

    let refused = GitHub.file_revisions(&connection(&fake, PUBLIC), &change(), path);

    assert!(matches!(refused, Err(IntegrationError::Invalid(_))));
    assert!(fake.sent().is_empty());
}

#[test]
fn threads_map_their_side_and_who_may_resolve_them() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        THREADS,
        &json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
            "pageInfo": page_info(None),
            "nodes": [{
                "id": "t1", "path": CHANGED_PATH, "line": 4, "startLine": null,
                "diffSide": "LEFT", "isResolved": true, "isOutdated": false,
                "viewerCanResolve": false, "viewerCanUnresolve": true, "viewerCanReply": true,
                "comments": { "nodes": [comment("rc1")] },
            }],
        } } } } }),
    );

    let threads = GitHub
        .threads(&connection(&fake, PUBLIC), &change())
        .unwrap();

    let thread = &threads[0];
    assert_eq!(thread.side, Side::Old);
    assert_eq!(thread.line, Some(4));
    assert!(thread.resolved && thread.can_resolve);
    assert_eq!(thread.comments.len(), 1);
}

fn rest_comment() -> Value {
    json!({
        "id": 11, "node_id": COMMENT_NODE, "body": TEXT, "created_at": WHEN, "updated_at": WHEN,
        "html_url": "https://github.com/octo/hello/pull/7#issuecomment-11",
        "user": { "login": LOGIN, "html_url": "https://github.com/octo" },
    })
}

fn sent_body(fake: &Fake, index: usize) -> Value {
    fake.sent()[index].body.clone().unwrap()
}

#[test]
fn a_comment_posts_to_the_pull_requests_conversation() {
    let fake = fake();
    fake.reply(
        ISSUE_COMMENTS,
        CREATED,
        &[],
        rest_comment().to_string().into_bytes(),
    );

    let comment = GitHub
        .comment(&connection(&fake, PUBLIC), &change(), TEXT)
        .unwrap();

    assert_eq!(comment.id, COMMENT_NODE);
    assert_eq!(comment.author.unwrap().login, LOGIN);
    let sent = fake.sent();
    assert_eq!(
        (sent[0].method, sent[0].url.as_str()),
        (Method::Post, ISSUE_COMMENTS)
    );
    assert_eq!(sent_body(&fake, 0), json!({ "body": TEXT }));
}

#[test]
fn a_reply_is_a_mutation_that_is_never_kept() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        REPLY,
        &json!({ "data": { "addPullRequestReviewThreadReply": { "comment": comment("rc2") } } }),
    );
    let connection = Connection::new(
        CONNECTION_ID.to_owned(),
        Host::parse(PUBLIC).unwrap(),
        Credential::new([(TOKEN_FIELD.to_owned(), Secret::new(TOKEN.to_owned()))].into()),
        http(&fake),
        fresh_for(Duration::MAX),
    );

    let first = GitHub.reply(&connection, &change(), THREAD, TEXT).unwrap();
    GitHub.reply(&connection, &change(), THREAD, TEXT).unwrap();

    assert_eq!(first.id, "rc2");
    assert_eq!(fake.sent().len(), 2);
    assert_eq!(
        sent_body(&fake, 0)["variables"],
        json!({ "thread": THREAD, "body": TEXT })
    );
}

#[test_case(true, RESOLVE; "resolve")]
#[test_case(false, UNRESOLVE; "unresolve")]
fn resolving_names_only_the_thread(resolved: bool, operation: &str) {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        operation,
        &json!({ "data": { "thread": { "id": THREAD } } }),
    );

    GitHub
        .set_resolved(&connection(&fake, PUBLIC), &change(), THREAD, resolved)
        .unwrap();

    assert_eq!(fake.sent()[0].operation.as_deref(), Some(operation));
    assert_eq!(
        sent_body(&fake, 0)["variables"],
        json!({ "thread": THREAD })
    );
}

#[test]
fn a_review_sends_its_verdict_and_line_comments() {
    let fake = fake();
    fake.reply(
        REVIEWS,
        OK,
        &[],
        json!({
            "id": 5, "node_id": REVIEW_NODE, "user": { "login": LOGIN, "html_url": null },
            "state": "CHANGES_REQUESTED", "body": TEXT, "submitted_at": WHEN,
        })
        .to_string()
        .into_bytes(),
    );
    let review = ReviewSubmission {
        verdict: ReviewVerdict::RequestChanges,
        body: TEXT.to_owned(),
        comments: vec![
            DraftComment {
                path: CHANGED_PATH.to_owned(),
                line: 4,
                side: Side::New,
                start_line: Some(2),
                body: TEXT.to_owned(),
            },
            DraftComment {
                path: CHANGED_PATH.to_owned(),
                line: 9,
                side: Side::Old,
                start_line: Some(9),
                body: TEXT.to_owned(),
            },
        ],
    };

    let submitted = GitHub
        .submit_review(&connection(&fake, PUBLIC), &change(), &review)
        .unwrap();

    assert_eq!(submitted.id, REVIEW_NODE);
    assert_eq!(submitted.state, ReviewState::ChangesRequested);
    assert_eq!(
        sent_body(&fake, 0),
        json!({
            "event": "REQUEST_CHANGES", "body": TEXT, "comments": [
                { "path": CHANGED_PATH, "line": 4, "side": "RIGHT", "start_line": 2, "start_side": "RIGHT", "body": TEXT },
                { "path": CHANGED_PATH, "line": 9, "side": "LEFT", "body": TEXT },
            ],
        })
    );
}

#[test_case(OK, None; "merged")]
#[test_case(405, Some(Reason::Conflict); "not_mergeable")]
#[test_case(409, Some(Reason::Conflict); "head_moved")]
#[test_case(403, Some(Reason::Forbidden); "forbidden")]
#[test_case(422, Some(Reason::Failed); "refused")]
fn a_merge_names_the_head_it_expects(status: u16, refusal: Option<Reason>) {
    let fake = fake();
    fake.reply(MERGE, status, &[], br#"{"message":"no"}"#.to_vec());
    let merge = MergeSubmission {
        method: MergeMethod::Squash,
        title: Some(TEXT.to_owned()),
        message: None,
        expected_head_sha: HEAD.to_owned(),
    };

    let merged = GitHub.merge(&connection(&fake, PUBLIC), &change(), &merge);

    assert_eq!(merged.err().map(|error| error.reason()), refusal);
    assert_eq!(fake.sent()[0].method, Method::Put);
    assert_eq!(
        sent_body(&fake, 0),
        json!({ "merge_method": "squash", "commit_title": TEXT, "sha": HEAD })
    );
}

#[test_case(TargetState::Closed, "closed"; "close")]
#[test_case(TargetState::Open, "open"; "reopen")]
fn closing_and_reopening_patch_the_state(state: TargetState, sent: &str) {
    let fake = fake();
    fake.json(PULL, &pull());

    GitHub
        .set_state(&connection(&fake, PUBLIC), &change(), state)
        .unwrap();

    assert_eq!(
        (fake.sent()[0].method, fake.sent()[0].url.as_str()),
        (Method::Patch, PULL)
    );
    assert_eq!(sent_body(&fake, 0), json!({ "state": sent }));
}

#[test]
fn ready_for_review_marks_the_pull_requests_node() {
    let fake = fake();
    fake.json(PULL, &pull());
    fake.operation(
        GRAPHQL,
        READY,
        &json!({ "data": { "markPullRequestReadyForReview": { "pullRequest": { "id": PULL_NODE } } } }),
    );

    GitHub
        .set_state(&connection(&fake, PUBLIC), &change(), TargetState::Ready)
        .unwrap();

    let sent = fake.sent();
    assert_eq!(sent[1].operation.as_deref(), Some(READY));
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "pull": PULL_NODE })
    );
}

fn rest_issue(number: u64, repository: &str, pull: bool) -> Value {
    let mut issue = json!({
        "number": number, "title": "Greeting is not localized",
        "html_url": format!("https://github.com/octo/hello/issues/{number}"),
        "state": "open", "user": { "login": LOGIN, "html_url": null }, "assignee": null,
        "labels": [{ "name": "i18n" }], "body": "Say hello in French too.",
        "created_at": WHEN, "updated_at": WHEN, "repository_url": repository,
    });
    if pull {
        issue["pull_request"] = json!({ "url": PULL });
    }
    issue
}

fn issue_keys(page: &Page<Issue>) -> Vec<&str> {
    page.items.iter().map(|issue| issue.key.as_str()).collect()
}

#[test]
fn assigned_issues_leave_out_pull_requests() {
    let fake = fake();
    fake.json(PUBLIC_USER, &user());
    let assigned: String = Url::parse_with_params(
        REPO_ISSUES,
        &[
            ("assignee", LOGIN),
            ("state", "open"),
            ("sort", "updated"),
            ("direction", "desc"),
            ("per_page", "25"),
            ("page", "1"),
        ],
    )
    .unwrap()
    .into();
    fake.json(
        &assigned,
        &json!([
            rest_issue(3, REPO_URL, false),
            rest_issue(7, REPO_URL, true)
        ]),
    );

    let page = GitHub
        .search(
            &connection(&fake, PUBLIC),
            Some(&RepoRef::parse(REPO).unwrap()),
            "",
            None,
        )
        .unwrap();

    assert_eq!(issue_keys(&page), ["octo/hello#3"]);
    assert_eq!(page.next_cursor, None);
    let issue = &page.items[0];
    assert_eq!((issue.state.as_str(), issue.done), ("open", false));
    assert_eq!(issue.labels, ["i18n"]);
}

#[test]
fn a_number_is_read_first_then_searched_for_within_the_repo() {
    let fake = fake();
    fake.json(ISSUE_THREE, &rest_issue(3, REPO_URL, false));
    let search: String = Url::parse_with_params(
        SEARCH_ISSUES,
        &[
            ("q", "repo:octo/hello is:issue #3"),
            ("per_page", "25"),
            ("page", "1"),
        ],
    )
    .unwrap()
    .into();
    fake.json(
        &search,
        &json!({ "total_count": 4, "items": [
            rest_issue(5, REPO_URL, false),
            rest_issue(3, REPO_URL, false),
            rest_issue(7, REPO_URL, true),
            rest_issue(9, OTHER_REPO_URL, false),
        ] }),
    );

    let page = GitHub
        .search(
            &connection(&fake, PUBLIC),
            Some(&RepoRef::parse(REPO).unwrap()),
            "#3",
            None,
        )
        .unwrap();

    assert_eq!(issue_keys(&page), ["octo/hello#3", "octo/hello#5"]);
    assert_eq!(fake.sent()[0].url, ISSUE_THREE);
}

#[test]
fn an_issue_reads_with_its_comments() {
    let fake = fake();
    fake.json(ISSUE_THREE, &rest_issue(3, REPO_URL, false));
    fake.json(ISSUE_THREE_COMMENTS, &json!([rest_comment()]));

    let detail = GitHub
        .issue(
            &connection(&fake, PUBLIC),
            Some(&RepoRef::parse(REPO).unwrap()),
            "octo/hello#3",
        )
        .unwrap();

    assert_eq!(detail.body, "Say hello in French too.");
    assert_eq!(detail.reporter.unwrap().login, LOGIN);
    assert_eq!(detail.comments_list[0].id, COMMENT_NODE);
}

#[test]
fn a_pull_request_is_not_an_issue() {
    let fake = fake();
    fake.json(ISSUE_SEVEN, &rest_issue(7, REPO_URL, true));

    let refused = GitHub.issue(
        &connection(&fake, PUBLIC),
        Some(&RepoRef::parse(REPO).unwrap()),
        "7",
    );

    assert!(matches!(refused, Err(IntegrationError::NotFound(_))));
}

#[test]
fn issues_need_a_repo() {
    let fake = fake();

    let refused = GitHub.search(&connection(&fake, PUBLIC), None, "", None);

    assert!(matches!(refused, Err(IntegrationError::Invalid(_))));
    assert!(fake.sent().is_empty());
}

#[test_case("12", Some(12); "number")]
#[test_case(" #12 ", Some(12); "marked")]
#[test_case("octo/hello#12", Some(12); "full_key")]
#[test_case("Octo/Hello#12", Some(12); "full_key_in_another_case")]
#[test_case("octo/other#12", None; "another_repo")]
#[test_case("#", None; "no_number")]
#[test_case("+12", None; "signed")]
#[test_case("twelve", None; "words")]
fn an_issue_key_names_a_number_in_the_repo(key: &str, number: Option<u64>) {
    assert_eq!(number_in(&RepoRef::parse(REPO).unwrap(), key).ok(), number);
}

fn new_change(head: &str, title: &str) -> NewChangeRequest {
    NewChangeRequest {
        head: head.to_owned(),
        base: NEW_BASE.to_owned(),
        title: title.to_owned(),
        body: TEXT.to_owned(),
        draft: true,
    }
}

#[test_case(json!({ "push": true }), true; "may_push")]
#[test_case(json!({ "push": false, "pull": true }), false; "may_only_pull")]
#[test_case(Value::Null, true; "permissions_left_out")]
fn the_repository_says_whether_a_pull_request_can_be_opened(permissions: Value, can_create: bool) {
    let fake = fake();
    let mut repository = json!({ "default_branch": NEW_BASE });
    if !permissions.is_null() {
        repository["permissions"] = permissions;
    }
    fake.json(REPO_URL, &repository);

    let found = GitHub
        .repository(&connection(&fake, PUBLIC), &RepoRef::parse(REPO).unwrap())
        .unwrap();

    assert_eq!(found.default_branch, NEW_BASE);
    assert_eq!(found.can_create, can_create);
}

#[test]
fn creating_posts_the_branches_and_reads_the_pull_request_back() {
    let fake = fake();
    fake.reply(
        CREATE_PULLS,
        CREATED,
        &[],
        json!({ "number": NEW_NUMBER, "state": "open" })
            .to_string()
            .into_bytes(),
    );
    let mut created = summary("PENDING");
    created["number"] = json!(NEW_NUMBER);
    created["title"] = json!(NEW_TITLE);
    created["headRefName"] = json!(NEW_HEAD);
    fake.operation(
        GRAPHQL,
        SUMMARY,
        &json!({ "data": { "repository": { "pullRequest": created } } }),
    );

    let change = GitHub
        .create(
            &connection(&fake, PUBLIC),
            &RepoRef::parse(REPO).unwrap(),
            &new_change(NEW_HEAD, NEW_TITLE),
        )
        .unwrap();

    assert_eq!(
        (change.number, change.title.as_str()),
        (NEW_NUMBER, NEW_TITLE)
    );
    assert_eq!(change.head_ref, NEW_HEAD);
    assert_eq!(change.checks, Some(ChecksSummary::Pending));
    let sent = fake.sent();
    assert_eq!(
        (sent[0].method, sent[0].url.as_str()),
        (Method::Post, CREATE_PULLS)
    );
    assert_eq!(
        sent_body(&fake, 0),
        json!({ "head": NEW_HEAD, "base": NEW_BASE, "title": NEW_TITLE, "body": TEXT, "draft": true })
    );
    assert_eq!(sent[1].operation.as_deref(), Some(SUMMARY));
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "owner": "octo", "name": "hello", "number": NEW_NUMBER })
    );
}

#[test_case(json!({ "message": "Validation Failed", "errors": [{ "resource": "PullRequest", "code": "custom", "message": ALREADY_EXISTS }] }), Reason::Conflict, ALREADY_EXISTS; "already_open")]
#[test_case(json!({ "message": "Validation Failed", "errors": [{ "resource": "PullRequest", "code": "custom", "message": NO_COMMITS }] }), Reason::Failed, NO_COMMITS; "nothing_to_merge")]
#[test_case(json!({ "message": "Validation Failed", "errors": [] }), Reason::Failed, "Validation Failed"; "no_reasons")]
fn a_refused_create_keeps_githubs_reason(answer: Value, reason: Reason, message: &str) {
    let fake = fake();
    fake.reply(
        CREATE_PULLS,
        UNPROCESSABLE,
        &[],
        answer.to_string().into_bytes(),
    );

    let refused = GitHub
        .create(
            &connection(&fake, PUBLIC),
            &RepoRef::parse(REPO).unwrap(),
            &new_change(NEW_HEAD, NEW_TITLE),
        )
        .unwrap_err();

    assert_eq!(refused.reason(), reason);
    assert_eq!(refused.to_string(), message);
    assert_eq!(fake.sent().len(), 1);
}

#[test]
fn a_refused_review_names_githubs_reason_not_its_status() {
    let fake = fake();
    fake.reply(
        REVIEWS,
        UNPROCESSABLE,
        &[],
        json!({ "message": "Unprocessable Entity", "errors": [SELF_APPROVAL], "status": "422" })
            .to_string()
            .into_bytes(),
    );
    let review = ReviewSubmission {
        verdict: ReviewVerdict::Approve,
        body: TEXT.to_owned(),
        comments: Vec::new(),
    };

    let refused = GitHub
        .submit_review(&connection(&fake, PUBLIC), &change(), &review)
        .unwrap_err();

    assert_eq!(refused.reason(), Reason::Failed);
    assert_eq!(refused.to_string(), SELF_APPROVAL);
}

#[test_case("octo:feature2", NEW_TITLE; "head_in_a_fork")]
#[test_case(NEW_HEAD, "  "; "blank_title")]
#[test_case("", NEW_TITLE; "no_head")]
fn an_incomplete_create_is_refused_unsent(head: &str, title: &str) {
    let fake = fake();

    let refused = GitHub.create(
        &connection(&fake, PUBLIC),
        &RepoRef::parse(REPO).unwrap(),
        &new_change(head, title),
    );

    assert!(matches!(refused, Err(IntegrationError::Invalid(_))));
    assert!(fake.sent().is_empty());
}

fn login(name: &str) -> Value {
    json!({ "login": name, "url": format!("https://github.com/{name}"), "name": null })
}

fn reaction_group(content: &str, count: u64, reacted: bool, users: &[&str]) -> Value {
    let nodes: Vec<Value> = users.iter().map(|user| json!({ "login": user })).collect();
    json!({
        "content": content, "viewerHasReacted": reacted,
        "reactors": { "totalCount": count, "nodes": nodes },
    })
}

fn review(id: &str, author: &str, state: &str) -> Value {
    json!({ "id": id, "author": login(author), "state": state, "body": "", "submittedAt": WHEN, "reactionGroups": [] })
}

#[test]
fn the_detail_reads_reactions_labels_reviewers_and_what_the_viewer_may_do() {
    let fake = fake();
    let mut answer = detail("CLEAN", None);
    let pull = &mut answer["data"]["repository"]["pullRequest"];
    pull["author"] = login(AUTHOR);
    pull["labels"] = json!({ "nodes": [{ "name": BUG, "color": BUG_COLOR, "description": null }] });
    pull["headRepository"] = json!({ "viewerPermission": "READ" });
    pull["reactionGroups"] = json!([
        reaction_group("HEART", 2, true, &[REVIEWER, OTHER_REVIEWER]),
        reaction_group("ROCKET", 0, false, &[]),
    ]);
    pull["reviews"]["nodes"] = json!([
        review("r1", REVIEWER, "APPROVED"),
        review("r2", REVIEWER, "COMMENTED"),
        review("r3", AUTHOR, "COMMENTED"),
        review("r4", OTHER_REVIEWER, "CHANGES_REQUESTED"),
    ]);
    pull["reviewRequests"] = json!({ "nodes": [
        { "requestedReviewer": { "login": OTHER_REVIEWER, "name": null } },
        { "requestedReviewer": { "combinedSlug": TEAM, "name": "Core" } },
        { "requestedReviewer": {} },
    ] });
    fake.operation(GRAPHQL, DETAIL, &answer);

    let detail = GitHub.get(&connection(&fake, PUBLIC), &change()).unwrap();

    assert_eq!(
        detail.summary.labels,
        [Label {
            name: BUG.to_owned(),
            color: Some(BUG_COLOR.to_owned()),
            description: None
        }]
    );
    assert_eq!(
        detail.reactions,
        [ReactionGroup {
            reaction: Reaction::Heart,
            count: 2,
            viewer_reacted: true,
            users: vec![REVIEWER.to_owned(), OTHER_REVIEWER.to_owned()],
        }]
    );
    let reviewers: Vec<(&str, bool, ReviewerOutcome)> = detail
        .reviewers
        .iter()
        .map(|reviewer| {
            (
                reviewer.participant.login.as_str(),
                reviewer.participant.team,
                reviewer.outcome,
            )
        })
        .collect();
    assert_eq!(
        reviewers,
        [
            (REVIEWER, false, ReviewerOutcome::Approved),
            (OTHER_REVIEWER, false, ReviewerOutcome::Requested),
            (TEAM, true, ReviewerOutcome::Requested),
        ]
    );
    let viewer = detail.viewer;
    assert!(viewer.can_merge && viewer.can_triage && viewer.can_update_branch);
    assert!(!viewer.can_approve_workflows && !viewer.can_delete_branch && !viewer.is_author);
}

#[test_case(true, true, true, true; "own")]
#[test_case(false, true, true, false; "someone_elses")]
#[test_case(true, true, false, false; "undeletable")]
fn a_comment_is_editable_only_when_own_and_github_allows(
    authored: bool,
    update: bool,
    delete: bool,
    editable: bool,
) {
    let fake = fake();
    let mut answer = detail("CLEAN", None);
    let mut node = comment("c1");
    node["viewerDidAuthor"] = json!(authored);
    node["viewerCanUpdate"] = json!(update);
    node["viewerCanDelete"] = json!(delete);
    answer["data"]["repository"]["pullRequest"]["conversation"]["nodes"] = json!([node]);
    fake.operation(GRAPHQL, DETAIL, &answer);

    let detail = GitHub.get(&connection(&fake, PUBLIC), &change()).unwrap();

    assert_eq!(detail.comments_list[0].can_edit, editable);
}

#[test]
fn the_repository_names_its_clone_urls_and_files_their_revision() {
    let fake = fake();
    fake.json(
        REPO_URL,
        &json!({
            "default_branch": NEW_BASE, "clone_url": "https://github.com/octo/hello.git",
            "ssh_url": "git@github.com:octo/hello.git",
        }),
    );
    let mut blob = pull_file(CHANGED_PATH, "modified", Some("@@"), 1);
    blob["sha"] = json!(BLOB);
    fake.json(
        FILES_PAGE_ONE,
        &json!([blob, pull_file("b.rs", "modified", Some("@@ -1 +1 @@"), 1)]),
    );
    let connection = connection(&fake, PUBLIC);

    let repository = GitHub
        .repository(&connection, &RepoRef::parse(REPO).unwrap())
        .unwrap();
    let files = GitHub.files(&connection, &change()).unwrap();

    let clone = repository.clone_urls.unwrap();
    assert_eq!(clone.ssh.as_deref(), Some("git@github.com:octo/hello.git"));
    assert_eq!(files.items[0].revision.as_deref(), Some(BLOB));
    assert!(
        files.items[1]
            .revision
            .as_ref()
            .is_some_and(|revision| revision != BLOB)
    );
}

#[test_case(Some(NEW_TITLE), None, json!({ "title": NEW_TITLE }); "title")]
#[test_case(None, Some(TEXT), json!({ "body": TEXT }); "description")]
fn an_edit_patches_only_what_changed(title: Option<&str>, body: Option<&str>, sent: Value) {
    let fake = fake();
    fake.json(PULL, &pull());
    let edit = ChangeRequestEdit {
        title: title.map(str::to_owned),
        body: body.map(str::to_owned),
    };

    GitHub
        .edit(&connection(&fake, PUBLIC), &change(), &edit)
        .unwrap();

    assert_eq!(
        (fake.sent()[0].method, fake.sent()[0].url.as_str()),
        (Method::Patch, PULL)
    );
    assert_eq!(sent_body(&fake, 0), sent);
}

fn subject(kind: &str, number: u64, repo: &str, authored: bool) -> Value {
    json!({ "data": { "node": {
        "__typename": kind, "viewerDidAuthor": authored, "viewerCanUpdate": authored,
        "viewerCanDelete": authored,
        "pullRequest": { "number": number, "repository": { "nameWithOwner": repo } },
    } } })
}

#[test_case("IssueComment", COMMENT_NODE, EDIT_ISSUE_COMMENT, "updateIssueComment", "issueComment"; "conversation")]
#[test_case("PullRequestReviewComment", REVIEW_COMMENT_NODE, EDIT_REVIEW_COMMENT, "updatePullRequestReviewComment", "pullRequestReviewComment"; "line")]
fn an_own_comment_is_edited_by_its_kinds_mutation(
    kind: &str,
    id: &str,
    operation: &str,
    field: &str,
    payload: &str,
) {
    let fake = fake();
    fake.operation(GRAPHQL, SUBJECT, &subject(kind, NUMBER, "Octo/Hello", true));
    fake.operation(
        GRAPHQL,
        operation,
        &json!({ "data": { field: { payload: comment(id) } } }),
    );

    let edited = GitHub
        .edit_comment(&connection(&fake, PUBLIC), &change(), id, TEXT)
        .unwrap();

    assert_eq!(edited.id, id);
    let sent = fake.sent();
    assert_eq!(sent[0].operation.as_deref(), Some(SUBJECT));
    assert_eq!(sent_body(&fake, 0)["variables"], json!({ "id": id }));
    assert_eq!(sent[1].operation.as_deref(), Some(operation));
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "id": id, "body": TEXT })
    );
}

#[test_case("IssueComment", DELETE_ISSUE_COMMENT; "conversation")]
#[test_case("PullRequestReviewComment", DELETE_REVIEW_COMMENT; "line")]
fn an_own_comment_is_deleted_by_its_kinds_mutation(kind: &str, operation: &str) {
    let fake = fake();
    fake.operation(GRAPHQL, SUBJECT, &subject(kind, NUMBER, REPO, true));
    fake.operation(
        GRAPHQL,
        operation,
        &json!({ "data": { "deleted": { "clientMutationId": null } } }),
    );

    GitHub
        .delete_comment(&connection(&fake, PUBLIC), &change(), COMMENT_NODE)
        .unwrap();

    assert_eq!(fake.sent()[1].operation.as_deref(), Some(operation));
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "id": COMMENT_NODE })
    );
}

#[test_case(subject("IssueComment", NEW_NUMBER, REPO, true); "another_pull_request")]
#[test_case(subject("IssueComment", NUMBER, "octo/other", true); "another_repository")]
#[test_case(subject("PullRequestReview", NUMBER, REPO, true); "a_review")]
#[test_case(json!({ "data": { "node": { "__typename": "Issue" } } }); "not_a_comment")]
fn a_comment_elsewhere_is_not_found_and_untouched(answer: Value) {
    let fake = fake();
    fake.operation(GRAPHQL, SUBJECT, &answer);
    let connection = connection(&fake, PUBLIC);

    let edited = GitHub.edit_comment(&connection, &change(), COMMENT_NODE, TEXT);
    let deleted = GitHub.delete_comment(&connection, &change(), COMMENT_NODE);

    let expected = format!("{COMMENT_NODE} {NOT_ON_PULL}");
    assert!(matches!(edited, Err(IntegrationError::NotFound(message)) if message == expected));
    assert!(matches!(deleted, Err(IntegrationError::NotFound(_))));
    assert!(
        fake.sent()
            .iter()
            .all(|sent| sent.operation.as_deref() == Some(SUBJECT))
    );
}

#[test]
fn someone_elses_comment_is_forbidden_and_untouched() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        SUBJECT,
        &subject("IssueComment", NUMBER, REPO, false),
    );
    let connection = connection(&fake, PUBLIC);

    let edited = GitHub.edit_comment(&connection, &change(), COMMENT_NODE, TEXT);
    let deleted = GitHub.delete_comment(&connection, &change(), COMMENT_NODE);

    assert!(matches!(edited, Err(IntegrationError::Forbidden(message)) if message == NOT_OWN));
    assert!(matches!(deleted, Err(IntegrationError::Forbidden(_))));
    assert_eq!(fake.sent().len(), 2);
}

#[test]
fn a_reaction_on_the_description_names_the_pull_requests_node() {
    let fake = fake();
    fake.json(PULL, &pull());
    fake.operation(
        GRAPHQL,
        ADD_REACTION,
        &json!({ "data": { "addReaction": { "clientMutationId": null } } }),
    );
    let reaction = ReactionChange {
        subject: None,
        reaction: Reaction::ThumbsUp,
        on: true,
    };

    GitHub
        .react(&connection(&fake, PUBLIC), &change(), &reaction)
        .unwrap();

    assert_eq!(fake.sent()[1].operation.as_deref(), Some(ADD_REACTION));
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "subject": PULL_NODE, "content": "THUMBS_UP" })
    );
}

#[test_case(NUMBER, Some(REMOVE_REACTION); "on_this_pull_request")]
#[test_case(NEW_NUMBER, None; "on_another")]
fn a_reaction_on_a_review_is_taken_back_only_when_it_is_here(
    number: u64,
    sent_operation: Option<&str>,
) {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        SUBJECT,
        &subject("PullRequestReview", number, REPO, false),
    );
    fake.operation(
        GRAPHQL,
        REMOVE_REACTION,
        &json!({ "data": { "removeReaction": { "clientMutationId": null } } }),
    );
    let reaction = ReactionChange {
        subject: Some(REVIEW_NODE.to_owned()),
        reaction: Reaction::Eyes,
        on: false,
    };

    let reacted = GitHub.react(&connection(&fake, PUBLIC), &change(), &reaction);

    assert_eq!(reacted.is_ok(), sent_operation.is_some());
    let sent = fake.sent();
    assert_eq!(
        sent.get(1).and_then(|sent| sent.operation.as_deref()),
        sent_operation
    );
    if sent_operation.is_some() {
        assert_eq!(
            sent_body(&fake, 1)["variables"],
            json!({ "subject": REVIEW_NODE, "content": "EYES" })
        );
    }
}

fn candidates(users: Vec<Value>) -> Value {
    json!({ "data": { "repository": {
        "assignableUsers": { "nodes": users },
        "pullRequest": {
            "author": { "login": AUTHOR },
            "reviewRequests": { "nodes": [
                { "requestedReviewer": { "combinedSlug": TEAM, "name": "Core" } },
                { "requestedReviewer": { "login": REVIEWER, "name": NAME } },
            ] },
        },
    } } })
}

fn logins(items: &[Participant]) -> Vec<&str> {
    items.iter().map(|item| item.login.as_str()).collect()
}

#[test]
fn reviewer_candidates_list_requests_first_and_never_the_author() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        CANDIDATES,
        &candidates(vec![
            json!({ "login": AUTHOR, "name": null }),
            json!({ "login": OTHER_REVIEWER, "name": "" }),
            json!({ "login": REVIEWER, "name": NAME }),
        ]),
    );

    let listed = GitHub
        .reviewer_candidates(&connection(&fake, PUBLIC), &change(), " ")
        .unwrap();

    assert_eq!(logins(&listed.items), [TEAM, REVIEWER, OTHER_REVIEWER]);
    assert!(listed.items[0].team && !listed.items[1].team);
    assert_eq!(listed.items[2].name, None);
    assert!(!listed.truncated);
    assert_eq!(
        sent_body(&fake, 0)["variables"],
        json!({ "owner": "octo", "name": "hello", "number": NUMBER })
    );
}

#[test]
fn a_search_narrows_the_requests_and_a_full_page_is_truncated() {
    let fake = fake();
    let users = (0..CANDIDATE_PAGE)
        .map(|index| json!({ "login": format!("gr{index}"), "name": null }))
        .collect();
    fake.operation(GRAPHQL, CANDIDATES, &candidates(users));

    let listed = GitHub
        .reviewer_candidates(&connection(&fake, PUBLIC), &change(), "GR")
        .unwrap();

    assert_eq!(listed.items[0].login, REVIEWER);
    assert_eq!(listed.items.len(), CANDIDATE_PAGE + 1);
    assert!(listed.truncated);
    assert_eq!(sent_body(&fake, 0)["variables"]["query"], "GR");
}

#[test]
fn reviewers_are_asked_and_taken_back_by_login_and_team_slug() {
    let fake = fake();
    fake.method_reply(Method::Post, REQUESTED_REVIEWERS, CREATED, &json!({}));
    fake.method_reply(Method::Delete, REQUESTED_REVIEWERS, OK, &json!({}));
    let target = |login: &str, team: bool| ReviewerTarget {
        login: login.to_owned(),
        team,
    };
    let change_set = ReviewerChange {
        add: vec![target(REVIEWER, false), target(TEAM, true)],
        remove: vec![target(OTHER_REVIEWER, false)],
    };

    GitHub
        .set_reviewers(&connection(&fake, PUBLIC), &change(), &change_set)
        .unwrap();

    let sent = fake.sent();
    assert_eq!(
        (sent[0].method, sent[1].method),
        (Method::Post, Method::Delete)
    );
    assert_eq!(
        sent_body(&fake, 0),
        json!({ "reviewers": [REVIEWER], "team_reviewers": [TEAM_SLUG] })
    );
    assert_eq!(
        sent_body(&fake, 1),
        json!({ "reviewers": [OTHER_REVIEWER], "team_reviewers": [] })
    );
}

#[test]
fn label_candidates_keep_their_colour_and_say_when_more_exist() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        LABELS,
        &json!({ "data": { "repository": { "labels": {
            "pageInfo": page_info(Some(CURSOR)),
            "nodes": [{ "name": BUG, "color": BUG_COLOR, "description": "Something is broken" }],
        } } } }),
    );

    let listed = GitHub
        .label_candidates(&connection(&fake, PUBLIC), &RepoRef::parse(REPO).unwrap())
        .unwrap();

    assert!(listed.truncated);
    assert_eq!(listed.items[0].color.as_deref(), Some(BUG_COLOR));
    assert_eq!(
        sent_body(&fake, 0)["variables"],
        json!({ "owner": "octo", "name": "hello" })
    );
}

#[test]
fn labels_are_added_at_once_and_taken_off_one_at_a_time() {
    let fake = fake();
    fake.method_reply(Method::Post, ISSUE_LABELS, OK, &json!([]));
    fake.method_reply(Method::Delete, SPACED_LABEL_URL, OK, &json!([]));
    fake.method_reply(
        Method::Delete,
        BUG_LABEL_URL,
        NOT_FOUND_STATUS,
        &json!({ "message": "Label does not exist" }),
    );
    let labels = LabelChange {
        add: vec![TEXT.to_owned()],
        remove: vec![SPACED_LABEL.to_owned(), BUG.to_owned()],
    };

    GitHub
        .set_labels(&connection(&fake, PUBLIC), &change(), &labels)
        .unwrap();

    let sent: Vec<(Method, String)> = fake
        .sent()
        .into_iter()
        .map(|sent| (sent.method, sent.url))
        .collect();
    assert_eq!(
        sent,
        [
            (Method::Post, ISSUE_LABELS.to_owned()),
            (Method::Delete, SPACED_LABEL_URL.to_owned()),
            (Method::Delete, BUG_LABEL_URL.to_owned()),
        ]
    );
    assert_eq!(sent_body(&fake, 0), json!({ "labels": [TEXT] }));
}

#[test]
fn viewed_files_page_no_further_than_five_pages() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        VIEWED_FILES,
        &json!({ "data": { "repository": { "pullRequest": { "files": {
            "pageInfo": page_info(Some(CURSOR)),
            "nodes": [
                { "path": CHANGED_PATH, "viewerViewedState": "DISMISSED" },
                { "path": "b.rs", "viewerViewedState": "VIEWED" },
                { "path": "c.rs", "viewerViewedState": "UNVIEWED" },
            ],
        } } } } }),
    );

    let viewed = GitHub
        .viewed(&connection(&fake, PUBLIC), &change())
        .unwrap();

    assert_eq!(fake.sent().len(), VIEWED_PAGES);
    assert_eq!(sent_body(&fake, 1)["variables"]["after"], CURSOR);
    let states: Vec<ViewedState> = viewed.iter().take(3).map(|file| file.state).collect();
    assert_eq!(
        states,
        [
            ViewedState::Dismissed,
            ViewedState::Viewed,
            ViewedState::Unviewed
        ]
    );
}

#[test_case(true, MARK_FIELD; "mark")]
#[test_case(false, UNMARK_FIELD; "unmark")]
fn marking_sends_one_aliased_mutation_per_batch(viewed: bool, field: &str) {
    let fake = fake();
    fake.json(PULL, &pull());
    fake.operation(GRAPHQL, MARK_VIEWED, &json!({ "data": {} }));
    let paths: Vec<String> = (0..=MARKS_PER_REQUEST)
        .map(|index| format!("f{index}"))
        .collect();

    GitHub
        .set_viewed(&connection(&fake, PUBLIC), &change(), &paths, viewed)
        .unwrap();

    let sent = fake.sent();
    assert_eq!(sent.len(), 3);
    let first = sent_body(&fake, 1);
    let text = first["query"].as_str().unwrap();
    assert_eq!(text.matches(field).count(), MARKS_PER_REQUEST);
    assert_eq!(first["variables"]["pull"], PULL_NODE);
    assert_eq!(first["variables"]["p0"], "f0");
    assert_eq!(
        sent_body(&fake, 2)["variables"],
        json!({ "pull": PULL_NODE, "p0": format!("f{MARKS_PER_REQUEST}") })
    );
}

#[test]
fn the_detail_reads_how_the_pull_request_may_merge() {
    let fake = fake();
    let mut answer = detail("BEHIND", None);
    let repository = &mut answer["data"]["repository"];
    repository["autoMergeAllowed"] = json!(true);
    repository["mergeCommitAllowed"] = json!(false);
    repository["squashMergeAllowed"] = json!(true);
    repository["rebaseMergeAllowed"] = json!(true);
    let pull = &mut repository["pullRequest"];
    pull["viewerDidAuthor"] = json!(true);
    pull["isCrossRepository"] = json!(true);
    pull["isMergeQueueEnabled"] = json!(true);
    pull["autoMergeRequest"] = json!({ "mergeMethod": "SQUASH", "enabledBy": person() });
    pull["baseRef"] = json!({ "compare": { "behindBy": 3 } });
    fake.operation(GRAPHQL, DETAIL, &answer);

    let detail = GitHub.get(&connection(&fake, PUBLIC), &change()).unwrap();

    let auto_merge = detail.auto_merge.unwrap();
    assert_eq!(auto_merge.method, MergeMethod::Squash);
    assert_eq!(auto_merge.enabled_by.unwrap().login, LOGIN);
    assert!(detail.auto_merge_allowed && detail.merge_queue);
    assert_eq!(detail.behind_by, Some(3));
    assert_eq!(
        detail.merge_methods,
        Some(vec![MergeMethod::Squash, MergeMethod::Rebase])
    );
    assert_eq!(detail.verdicts, Some(vec![ReviewVerdict::Comment]));
    assert!(detail.viewer.can_approve_workflows);
    assert_eq!(sent_body(&fake, 0)["variables"]["pullHead"], PULL_HEAD);
}

#[test]
fn a_detail_without_merge_settings_names_no_methods() {
    let fake = fake();
    fake.operation(GRAPHQL, DETAIL, &detail("CLEAN", None));

    let detail = GitHub.get(&connection(&fake, PUBLIC), &change()).unwrap();

    assert_eq!(
        (detail.merge_methods, detail.verdicts, detail.behind_by),
        (None, None, None)
    );
    assert!(!detail.auto_merge_allowed && !detail.viewer.can_approve_workflows);
}

fn branch_state(state: &str, changes: &[(&str, Value)]) -> Value {
    let mut answer = json!({ "data": { "repository": { "pullRequest": {
        "id": PULL_NODE, "state": state, "headRefName": HEAD_BRANCH, "headRefOid": HEAD,
        "baseRefName": NEW_BASE, "isCrossRepository": false,
        "headRef": { "target": { "oid": HEAD } },
        "headRepository": { "id": HEAD_REPOSITORY_NODE, "defaultBranchRef": { "name": NEW_BASE } },
        "baseRef": { "compare": { "behindBy": 2 } },
    } } } });
    for (field, value) in changes {
        answer["data"]["repository"]["pullRequest"][*field] = value.clone();
    }
    answer
}

fn operations(fake: &Fake) -> Vec<String> {
    fake.sent()
        .into_iter()
        .map(|sent| sent.operation.unwrap_or(sent.url))
        .collect()
}

fn update(method: UpdateMethod) -> BranchUpdate {
    BranchUpdate {
        method,
        expected_head_sha: HEAD.to_owned(),
    }
}

#[test]
fn updating_a_branch_names_the_head_and_the_method() {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &branch_state("OPEN", &[]));
    fake.operation(
        GRAPHQL,
        UPDATE_BRANCH,
        &json!({ "data": { "updatePullRequestBranch": { "pullRequest": { "id": PULL_NODE } } } }),
    );

    GitHub
        .update_branch(
            &connection(&fake, PUBLIC),
            &change(),
            &update(UpdateMethod::Rebase),
        )
        .unwrap();

    assert_eq!(operations(&fake), [BRANCH_STATE, UPDATE_BRANCH]);
    assert_eq!(
        sent_body(&fake, 0)["variables"],
        json!({ "owner": "octo", "name": "hello", "number": NUMBER, "pullHead": PULL_HEAD })
    );
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "pull": PULL_NODE, "head": HEAD, "method": "REBASE" })
    );
}

#[test]
fn a_branch_already_up_to_date_is_left_alone() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        BRANCH_STATE,
        &branch_state(
            "OPEN",
            &[("baseRef", json!({ "compare": { "behindBy": 0 } }))],
        ),
    );

    GitHub
        .update_branch(
            &connection(&fake, PUBLIC),
            &change(),
            &update(UpdateMethod::Merge),
        )
        .unwrap();

    assert_eq!(operations(&fake), [BRANCH_STATE]);
}

#[test_case(branch_state("CLOSED", &[]), NOT_OPEN; "closed")]
#[test_case(branch_state("OPEN", &[("headRefOid", json!(MOVED))]), HEAD_MOVED; "head_moved")]
fn an_update_that_cannot_apply_is_a_conflict(state: Value, message: &str) {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &state);

    let refused = GitHub.update_branch(
        &connection(&fake, PUBLIC),
        &change(),
        &update(UpdateMethod::Merge),
    );

    assert!(matches!(refused, Err(IntegrationError::Conflict(text)) if text == message));
    assert_eq!(operations(&fake), [BRANCH_STATE]);
}

#[test]
fn a_head_pushed_during_an_update_is_a_conflict() {
    let fake = fake();
    let state_key = format!("{GRAPHQL}#{BRANCH_STATE}");
    fake.json_once(&state_key, &branch_state("OPEN", &[]));
    fake.operation(
        GRAPHQL,
        BRANCH_STATE,
        &branch_state("OPEN", &[("headRefOid", json!(MOVED))]),
    );
    fake.operation(
        GRAPHQL,
        UPDATE_BRANCH,
        &json!({ "data": null, "errors": [{ "message": "Expected head does not match" }] }),
    );

    let refused = GitHub.update_branch(
        &connection(&fake, PUBLIC),
        &change(),
        &update(UpdateMethod::Merge),
    );

    assert!(matches!(refused, Err(IntegrationError::Conflict(text)) if text == HEAD_MOVED));
    assert_eq!(
        operations(&fake),
        [BRANCH_STATE, UPDATE_BRANCH, BRANCH_STATE]
    );
}

#[test]
fn deleting_a_branch_expects_the_head_it_was_shown() {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &branch_state("MERGED", &[]));
    fake.operation(
        GRAPHQL,
        DELETE_BRANCH,
        &json!({ "data": { "updateRefs": { "clientMutationId": null } } }),
    );

    GitHub
        .delete_branch(&connection(&fake, PUBLIC), &change(), HEAD)
        .unwrap();

    assert_eq!(operations(&fake), [BRANCH_STATE, DELETE_BRANCH]);
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "repository": HEAD_REPOSITORY_NODE, "ref": "refs/heads/feature", "before": HEAD, "after": NO_OBJECT })
    );
}

#[test_case(branch_state("OPEN", &[]), HEAD, STILL_OPEN; "open")]
#[test_case(branch_state("CLOSED", &[("headRefName", json!(NEW_BASE)), ("headRepository", json!({ "id": HEAD_REPOSITORY_NODE, "defaultBranchRef": null }))]), HEAD, HEAD_IS_BASE; "head_is_base")]
#[test_case(branch_state("CLOSED", &[("headRepository", json!({ "id": HEAD_REPOSITORY_NODE, "defaultBranchRef": { "name": HEAD_BRANCH } }))]), HEAD, DEFAULT_BRANCH; "default_branch")]
#[test_case(branch_state("CLOSED", &[("headRef", json!({ "target": { "oid": MOVED } }))]), HEAD, HEAD_MOVED; "branch_moved_on")]
#[test_case(branch_state("CLOSED", &[]), MOVED, HEAD_MOVED; "another_head_expected")]
fn a_branch_that_must_stay_is_a_conflict(state: Value, expected: &str, message: &str) {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &state);

    let refused = GitHub.delete_branch(&connection(&fake, PUBLIC), &change(), expected);

    assert!(matches!(refused, Err(IntegrationError::Conflict(text)) if text == message));
    assert_eq!(operations(&fake), [BRANCH_STATE]);
}

#[test_case(("headRef", Value::Null); "branch_gone")]
#[test_case(("headRepository", Value::Null); "repository_gone")]
fn a_branch_already_gone_counts_as_deleted(change_field: (&str, Value)) {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        BRANCH_STATE,
        &branch_state("CLOSED", &[change_field]),
    );

    GitHub
        .delete_branch(&connection(&fake, PUBLIC), &change(), HEAD)
        .unwrap();

    assert_eq!(operations(&fake), [BRANCH_STATE]);
}

#[test_case(Some(MergeMethod::Squash), ENABLE_AUTO_MERGE, json!({ "pull": PULL_NODE, "head": HEAD, "method": "SQUASH" }); "enable")]
#[test_case(None, DISABLE_AUTO_MERGE, json!({ "pull": PULL_NODE }); "disable")]
fn auto_merge_is_armed_and_disarmed_on_the_pull_requests_node(
    method: Option<MergeMethod>,
    operation: &str,
    variables: Value,
) {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &branch_state("OPEN", &[]));
    fake.operation(
        GRAPHQL,
        operation,
        &json!({ "data": { "done": { "pullRequest": { "id": PULL_NODE } } } }),
    );
    let auto_merge = AutoMergeChange {
        method,
        expected_head_sha: HEAD.to_owned(),
    };

    GitHub
        .set_auto_merge(&connection(&fake, PUBLIC), &change(), &auto_merge)
        .unwrap();

    assert_eq!(operations(&fake), [BRANCH_STATE, operation]);
    assert_eq!(sent_body(&fake, 1)["variables"], variables);
}

#[test]
fn auto_merge_on_a_moved_head_is_a_conflict() {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &branch_state("OPEN", &[]));
    let auto_merge = AutoMergeChange {
        method: Some(MergeMethod::Merge),
        expected_head_sha: MOVED.to_owned(),
    };

    let refused = GitHub.set_auto_merge(&connection(&fake, PUBLIC), &change(), &auto_merge);

    assert!(matches!(refused, Err(IntegrationError::Conflict(text)) if text == HEAD_MOVED));
    assert_eq!(operations(&fake), [BRANCH_STATE]);
}

#[test]
fn reverting_answers_the_new_pull_request() {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &branch_state("MERGED", &[]));
    let mut reverting = summary("PENDING");
    reverting["number"] = json!(NEW_NUMBER);
    fake.operation(
        GRAPHQL,
        REVERT,
        &json!({ "data": { "revertPullRequest": { "revertPullRequest": reverting } } }),
    );

    let reverted = GitHub
        .revert(&connection(&fake, PUBLIC), &change())
        .unwrap();

    assert_eq!(reverted.number, NEW_NUMBER);
    assert_eq!(
        sent_body(&fake, 1)["variables"],
        json!({ "pull": PULL_NODE })
    );
}

#[test_case("OPEN"; "open")]
#[test_case("CLOSED"; "closed_unmerged")]
fn only_a_merged_pull_request_reverts(state: &str) {
    let fake = fake();
    fake.operation(GRAPHQL, BRANCH_STATE, &branch_state(state, &[]));

    let refused = GitHub.revert(&connection(&fake, PUBLIC), &change());

    assert!(matches!(refused, Err(IntegrationError::Conflict(text)) if text == NOT_MERGED));
    assert_eq!(operations(&fake), [BRANCH_STATE]);
}

fn fork_pull(sha: &str, branch: &str, owner: &str) -> Value {
    json!({
        "node_id": PULL_NODE,
        "head": { "sha": sha, "ref": branch, "repo": { "full_name": format!("{owner}/hello"), "owner": { "login": owner } } },
        "base": { "sha": BASE, "ref": NEW_BASE, "repo": { "full_name": REPO, "owner": { "login": LOGIN } } },
    })
}

fn run(id: u64, branch: &str, conclusion: &str) -> Value {
    json!({
        "id": id, "name": WORKFLOW, "head_branch": branch, "head_sha": HEAD, "status": "completed",
        "conclusion": conclusion, "html_url": format!("https://github.com/octo/hello/actions/runs/{id}"),
        "created_at": WHEN,
    })
}

fn waiting(fake: &Fake) {
    fake.json(
        WAITING_RUNS,
        &json!({ "total_count": 3, "workflow_runs": [
            run(1, HEAD_BRANCH, ACTION_REQUIRED),
            run(2, HEAD_BRANCH, ACTION_REQUIRED),
            run(3, NEW_BASE, ACTION_REQUIRED),
        ] }),
    );
}

#[test]
fn approving_lets_each_run_still_waiting_on_the_head_run() {
    let fake = fake();
    fake.json(PULL, &fork_pull(HEAD, HEAD_BRANCH, FORK_OWNER));
    waiting(&fake);
    fake.json(RUN_ONE, &run(1, HEAD_BRANCH, ACTION_REQUIRED));
    fake.json(RUN_TWO, &run(2, HEAD_BRANCH, "success"));
    fake.method_reply(Method::Post, APPROVE_ONE, CREATED, &json!({}));

    GitHub
        .approve_workflows(&connection(&fake, PUBLIC), &change(), HEAD)
        .unwrap();

    let sent: Vec<(Method, String)> = fake
        .sent()
        .into_iter()
        .map(|sent| (sent.method, sent.url))
        .collect();
    assert_eq!(
        sent,
        [
            (Method::Get, PULL.to_owned()),
            (Method::Get, WAITING_RUNS.to_owned()),
            (Method::Get, PULL.to_owned()),
            (Method::Get, RUN_ONE.to_owned()),
            (Method::Post, APPROVE_ONE.to_owned()),
            (Method::Get, PULL.to_owned()),
            (Method::Get, RUN_TWO.to_owned()),
        ]
    );
    assert!(!sent.iter().any(|(_, url)| url == APPROVE_TWO));
}

#[test_case(fork_pull(MOVED, HEAD_BRANCH, FORK_OWNER); "head_moved")]
#[test_case(fork_pull(HEAD, NEW_HEAD, FORK_OWNER); "branch_changed")]
#[test_case(fork_pull(HEAD, HEAD_BRANCH, LOGIN); "owner_changed")]
fn a_head_that_changes_before_an_approval_stops_it(changed: Value) {
    let fake = fake();
    fake.json_once(PULL, &fork_pull(HEAD, HEAD_BRANCH, FORK_OWNER));
    fake.json(PULL, &changed);
    waiting(&fake);

    let refused = GitHub.approve_workflows(&connection(&fake, PUBLIC), &change(), HEAD);

    assert!(matches!(refused, Err(IntegrationError::Conflict(text)) if text == HEAD_MOVED));
    assert!(fake.sent().iter().all(|sent| sent.method == Method::Get));
}

#[test_case(pull(), HEAD, |error| matches!(error, IntegrationError::Invalid(text) if text == SAME_REPOSITORY); "same_repository")]
#[test_case(fork_pull(HEAD, HEAD_BRANCH, FORK_OWNER), MOVED, |error| matches!(error, IntegrationError::Conflict(text) if text == HEAD_MOVED); "another_head_expected")]
fn approving_what_needs_none_is_refused_unsent(
    found: Value,
    expected: &str,
    refusal: fn(&IntegrationError) -> bool,
) {
    let fake = fake();
    fake.json(PULL, &found);

    let refused = GitHub
        .approve_workflows(&connection(&fake, PUBLIC), &change(), expected)
        .unwrap_err();

    assert!(refusal(&refused), "{refused:?}");
    assert_eq!(operations(&fake), [PULL]);
}

#[test]
fn runs_waiting_for_approval_show_as_checks() {
    let fake = fake();
    fake.json(PULL, &fork_pull(HEAD, HEAD_BRANCH, FORK_OWNER));
    fake.json(CHECK_RUNS, &json!({ "total_count": 0, "check_runs": [] }));
    fake.json(STATUSES, &json!({ "statuses": [] }));
    fake.json(
        WAITING_RUNS,
        &json!({ "total_count": 2, "workflow_runs": [
            run(1, HEAD_BRANCH, ACTION_REQUIRED),
            run(3, NEW_BASE, ACTION_REQUIRED),
        ] }),
    );

    let checks = GitHub
        .checks(&connection(&fake, PUBLIC), &change())
        .unwrap();

    let checks = checks.items;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].name, WORKFLOW);
    assert_eq!(checks[0].conclusion, Some(CheckConclusion::ActionRequired));
    assert_eq!(checks[0].summary.as_deref(), Some(AWAITS_APPROVAL));
}

fn search_query(repos: &[&str], extra: Value) -> SearchQuery {
    let mut query = json!({ "repos": repos });
    query
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(query).unwrap()
}

fn repos(names: &[&str]) -> Vec<RepoRef> {
    names
        .iter()
        .map(|name| RepoRef::parse(name).unwrap())
        .collect()
}

fn search_row(repo: &str, labels: &[&str], mergeable: &str, requested: &[&str]) -> Value {
    let mut row = summary("SUCCESS");
    row["__typename"] = json!("PullRequest");
    row["labels"] = json!({ "nodes": labels.iter().map(|name| json!({ "name": name, "color": BUG_COLOR })).collect::<Vec<_>>() });
    row["repository"] = json!({ "nameWithOwner": repo });
    row["mergeable"] = json!(mergeable);
    row["mergeStateStatus"] = json!("CLEAN");
    row["reviewRequests"] = json!({ "nodes": requested.iter().map(|login| json!({ "requestedReviewer": { "login": login } })).collect::<Vec<_>>() });
    row
}

fn search_answer(rows: Vec<Value>, next: Option<&str>) -> Value {
    json!({ "data": { "viewer": { "login": OTHER_REVIEWER }, "search": { "pageInfo": page_info(next), "nodes": rows } } })
}

#[test]
fn a_search_names_every_qualifier_with_quoted_values() {
    let query = search_query(
        &[REPO],
        json!({
            "text": "fix \"the\" bug", "state": "closed", "involvement": "reviewing",
            "labels": [BUG, SPACED_LABEL], "exclude_labels": ["wont\"fix"], "author": "al\"an",
            "draft": false, "review": "changes_requested", "checks": "failure",
        }),
    );
    let repos = repos(&[REPO, OTHER_REPO]);
    let repos: Vec<&RepoRef> = repos.iter().collect();

    assert_eq!(
        search_text(&query, &repos),
        "is:pr is:closed is:unmerged review-requested:@me \"fix the bug\" label:\"bug\",\"good first issue\" \
         -label:\"wontfix\" author:\"alan\" draft:false review:changes_requested status:failure \
         sort:updated-desc repo:octo/hello repo:octo/other"
    );
}

#[test_case(json!({}), "is:pr is:open sort:updated-desc repo:octo/hello"; "open_by_default")]
#[test_case(json!({ "state": "merged", "involvement": "authored" }), "is:pr is:merged author:@me sort:updated-desc repo:octo/hello"; "merged_authored")]
#[test_case(json!({ "state": "all", "text": "\"\"", "labels": [" "], "draft": true, "review": "none", "checks": "pending" }), "is:pr draft:true review:none status:pending sort:updated-desc repo:octo/hello"; "empty_values_left_out")]
#[test_case(json!({ "review": "required", "checks": "success" }), "is:pr is:open review:required status:success sort:updated-desc repo:octo/hello"; "required_and_passing")]
#[test_case(json!({ "review": "approved" }), "is:pr is:open review:approved sort:updated-desc repo:octo/hello"; "approved")]
fn a_search_names_its_state_and_involvement(extra: Value, text: &str) {
    let query = search_query(&[REPO], extra);
    let repos = repos(&[REPO]);

    assert_eq!(search_text(&query, &[&repos[0]]), text);
}

#[test]
fn a_search_maps_rows_and_keeps_githubs_cursor() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        SEARCH,
        &search_answer(
            vec![search_row(REPO, &[BUG], "CONFLICTING", &[OTHER_REVIEWER])],
            Some(CURSOR),
        ),
    );
    let query = search_query(&[REPO, NESTED_REPO], json!({ "limit": 20 }));

    let found = GitHub
        .search_change_requests(&connection(&fake, PUBLIC), &query)
        .unwrap();

    assert_eq!(found.cursor.as_deref(), Some(CURSOR));
    let entry = &found.entries[0];
    assert_eq!(entry.repo.as_str(), REPO);
    assert_eq!(entry.change.number, NUMBER);
    assert_eq!(entry.change.labels[0].name, BUG);
    assert!(entry.review_requested);
    assert_eq!(entry.mergeable, Some(Mergeable::Conflicted));
    assert_eq!(
        found.errors_by_repo[NESTED_REPO].reason,
        Reason::Invalid,
        "{found:?}"
    );
    let variables = &sent_body(&fake, 0)["variables"];
    assert_eq!(variables["first"], 20);
    assert_eq!(
        variables["query"],
        "is:pr is:open sort:updated-desc repo:octo/hello"
    );
    assert_eq!(operations(&fake), [SEARCH]);
}

fn coverage_answer(searched: u64, total: Option<u64>) -> Value {
    json!({ "data": {
        "s0": { "issueCount": searched },
        "r0": total.map(|total| json!({ "pullRequests": { "totalCount": total } })),
    } })
}

fn repository_pulls(repo: &str) -> Value {
    json!({ "data": { "viewer": { "login": OTHER_REVIEWER }, "repository": { "pullRequests": { "nodes": [
        search_row(repo, &[BUG], "MERGEABLE", &[]),
        search_row(repo, &[SPACED_LABEL], "MERGEABLE", &[]),
    ] } } } })
}

#[test]
fn a_repository_search_skips_is_read_directly_and_its_coverage_kept() {
    let fake = fake();
    fake.operation(GRAPHQL, SEARCH, &search_answer(Vec::new(), None));
    fake.operation(GRAPHQL, COVERAGE, &coverage_answer(0, Some(2)));
    fake.operation(GRAPHQL, REPOSITORY_PULLS, &repository_pulls(UNINDEXED_REPO));
    let query = search_query(&[UNINDEXED_REPO], json!({ "labels": [BUG] }));
    let connection = connection(&fake, PUBLIC);

    let first = GitHub.search_change_requests(&connection, &query).unwrap();
    let second = GitHub.search_change_requests(&connection, &query).unwrap();

    assert_eq!(first, second);
    assert_eq!(first.entries.len(), 1, "{first:?}");
    assert_eq!(first.entries[0].change.labels[0].name, BUG);
    assert_eq!(
        operations(&fake),
        [SEARCH, COVERAGE, REPOSITORY_PULLS, SEARCH, REPOSITORY_PULLS]
    );
    let coverage = &sent_body(&fake, 1)["variables"];
    assert_eq!(
        (&coverage["q0"], &coverage["o0"], &coverage["n0"]),
        (
            &json!(format!("is:pr repo:{UNINDEXED_REPO}")),
            &json!(LOGIN),
            &json!("unindexed")
        )
    );
    assert_eq!(sent_body(&fake, 2)["variables"]["states"], json!(["OPEN"]));
}

#[test_case(EMPTY_REPO, coverage_answer(0, Some(0)), None; "without_pull_requests")]
#[test_case(MISSING_REPO, coverage_answer(0, None), Some(Reason::NotFound); "unreadable")]
fn a_repository_search_finds_nothing_in_is_not_read(
    repo: &str,
    coverage: Value,
    error: Option<Reason>,
) {
    let fake = fake();
    fake.operation(GRAPHQL, SEARCH, &search_answer(Vec::new(), None));
    fake.operation(GRAPHQL, COVERAGE, &coverage);

    let found = GitHub
        .search_change_requests(
            &connection(&fake, PUBLIC),
            &search_query(&[repo], json!({})),
        )
        .unwrap();

    assert!(found.entries.is_empty());
    assert_eq!(
        found.errors_by_repo.get(repo).map(|error| error.reason),
        error
    );
    assert_eq!(operations(&fake), [SEARCH, COVERAGE]);
}

#[test]
fn a_truncated_page_checks_no_coverage() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        SEARCH,
        &search_answer(vec![search_row(REPO, &[], "UNKNOWN", &[])], Some(CURSOR)),
    );

    let found = GitHub
        .search_change_requests(
            &connection(&fake, PUBLIC),
            &search_query(&[REPO, OTHER_REPO], json!({})),
        )
        .unwrap();

    assert_eq!(found.entries[0].mergeable, Some(Mergeable::Unknown));
    assert!(!found.entries[0].review_requested);
    assert_eq!(operations(&fake), [SEARCH]);
}

#[test]
fn stats_ask_for_every_change_in_one_aliased_query() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        STATS,
        &json!({ "data": {
            "c0": { "pullRequest": { "additions": 3, "deletions": 1, "changedFiles": 2 } },
            "c1": null,
        } }),
    );
    let other = ChangeRequestRef {
        repo: RepoRef::parse(OTHER_REPO).unwrap(),
        number: NEW_NUMBER,
    };

    let stats = GitHub
        .stats(&connection(&fake, PUBLIC), &[change(), other])
        .unwrap();

    assert_eq!(
        stats
            .iter()
            .map(|stats| (stats.additions, stats.deletions, stats.changed_files))
            .collect::<Vec<_>>(),
        [(Some(3), Some(1), Some(2)), (None, None, None)]
    );
    assert_eq!(stats[1].change.number, NEW_NUMBER);
    let sent = sent_body(&fake, 0);
    assert_eq!(
        sent["variables"],
        json!({ "o0": LOGIN, "n0": "hello", "k0": NUMBER, "o1": LOGIN, "n1": "other", "k1": NEW_NUMBER })
    );
    let text = sent["query"].as_str().unwrap();
    assert!(
        text.contains("c0: repository(owner: $o0, name: $n0) { pullRequest(number: $k0)")
            && text.contains("c1: repository(owner: $o1, name: $n1)"),
        "{text}"
    );
}

fn repository_node(path: &str) -> Value {
    json!({
        "nameWithOwner": path, "description": "", "isPrivate": true,
        "url": format!("https://github.com/{path}"), "sshUrl": format!("git@github.com:{path}.git"),
        "defaultBranchRef": { "name": NEW_BASE }, "updatedAt": WHEN,
    })
}

#[test]
fn an_empty_repository_query_lists_the_accounts_own() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        REPOSITORY_LIST,
        &json!({ "data": { "viewer": { "repositories": {
            "pageInfo": page_info(Some(CURSOR)), "nodes": [repository_node(REPO)],
        } } } }),
    );

    let page = GitHub
        .search_repositories(&connection(&fake, PUBLIC), " ", None)
        .unwrap();

    assert_eq!(page.next_cursor.as_deref(), Some(CURSOR));
    let repository = &page.items[0];
    assert_eq!(repository.path.as_str(), REPO);
    assert_eq!(repository.description, None);
    assert_eq!(
        repository.clone_urls.https,
        "https://github.com/octo/hello.git"
    );
    assert_eq!(
        repository.clone_urls.ssh.as_deref(),
        Some("git@github.com:octo/hello.git")
    );
    assert_eq!(repository.default_branch.as_deref(), Some(NEW_BASE));
    assert_eq!(
        sent_body(&fake, 0)["variables"],
        json!({ "first": 30, "after": null })
    );
}

#[test]
fn a_repository_query_searches_names() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        REPOSITORY_SEARCH,
        &json!({ "data": { "search": {
            "pageInfo": page_info(None),
            "nodes": [{ "__typename": "Repository", "nameWithOwner": REPO, "description": "Says hello",
                        "isPrivate": false, "url": "https://github.com/octo/hello", "sshUrl": null,
                        "defaultBranchRef": null, "updatedAt": WHEN }, { "__typename": "User" }],
        } } }),
    );

    let page = GitHub
        .search_repositories(&connection(&fake, PUBLIC), "hel\"lo", Some(CURSOR))
        .unwrap();

    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].default_branch, None);
    assert_eq!(
        sent_body(&fake, 0)["variables"],
        json!({ "query": "\"hello\" in:name", "first": 30, "after": CURSOR })
    );
}

#[test]
fn owners_are_the_account_then_organizations_it_may_create_in() {
    let fake = fake();
    fake.operation(
        GRAPHQL,
        REPOSITORY_OWNERS,
        &json!({ "data": { "viewer": { "login": OTHER_REVIEWER, "name": "Ada Lovelace", "organizations": { "nodes": [
            { "login": LOGIN, "name": NAME, "viewerCanCreateRepositories": true },
            { "login": FORK_OWNER, "name": null, "viewerCanCreateRepositories": false },
        ] } } } }),
    );

    let owners = GitHub.owners(&connection(&fake, PUBLIC)).unwrap();

    assert_eq!(
        owners
            .iter()
            .map(|owner| (owner.id.as_str(), owner.login.as_str(), owner.kind))
            .collect::<Vec<_>>(),
        [
            ("user:ada", OTHER_REVIEWER, OwnerKind::User),
            ("org:octo", LOGIN, OwnerKind::Group),
        ]
    );
}

fn created_repository(path: &str) -> Value {
    json!({
        "full_name": path, "description": TEXT, "private": true,
        "html_url": format!("https://github.com/{path}"), "clone_url": format!("https://github.com/{path}.git"),
        "ssh_url": format!("git@github.com:{path}.git"), "updated_at": WHEN,
    })
}

#[test_case("user:ada", USER_REPOS, "ada/new"; "under_the_account")]
#[test_case("org:octo", ORG_REPOS, "octo/new"; "under_an_organization")]
fn a_repository_is_created_under_its_owner(owner: &str, url: &str, path: &str) {
    let fake = fake();
    fake.method_reply(Method::Post, url, CREATED, &created_repository(path));
    let repository = NewRepository {
        owner: owner.to_owned(),
        name: NEW_REPOSITORY.to_owned(),
        private: true,
        description: Some(TEXT.to_owned()),
    };

    let created = GitHub
        .create_repository(&connection(&fake, PUBLIC), &repository)
        .unwrap();

    assert_eq!(created.path.as_str(), path);
    assert_eq!(created.default_branch, None);
    assert_eq!(
        sent_body(&fake, 0),
        json!({ "name": NEW_REPOSITORY, "private": true, "description": TEXT })
    );
}

#[test]
fn a_taken_repository_name_is_a_conflict() {
    let fake = fake();
    fake.method_reply(
        Method::Post,
        USER_REPOS,
        UNPROCESSABLE,
        &json!({ "message": "Repository creation failed.", "errors": [
            { "resource": "Repository", "code": "custom", "field": "name", "message": "name already exists on this account" },
        ] }),
    );
    let repository = NewRepository {
        owner: "user:ada".to_owned(),
        name: NEW_REPOSITORY.to_owned(),
        private: false,
        description: None,
    };

    let refused = GitHub.create_repository(&connection(&fake, PUBLIC), &repository);

    assert!(matches!(refused, Err(IntegrationError::Conflict(text)) if text == NAME_TAKEN));
    assert_eq!(
        sent_body(&fake, 0),
        json!({ "name": NEW_REPOSITORY, "private": false })
    );
}

#[test_case("ada"; "without_a_kind")]
#[test_case("org:"; "without_a_login")]
fn an_unknown_owner_is_refused_unsent(owner: &str) {
    let fake = fake();
    let repository = NewRepository {
        owner: owner.to_owned(),
        name: NEW_REPOSITORY.to_owned(),
        private: false,
        description: None,
    };

    let refused = GitHub.create_repository(&connection(&fake, PUBLIC), &repository);

    assert!(matches!(refused, Err(IntegrationError::Invalid(text)) if text == UNKNOWN_OWNER));
    assert!(fake.sent().is_empty());
}

#[test_case(fork_pull(HEAD, HEAD_BRANCH, LOGIN), true; "same_repository")]
#[test_case(fork_pull(HEAD, HEAD_BRANCH, FORK_OWNER), false; "fork")]
#[test_case(json!({
    "node_id": PULL_NODE, "head": { "sha": HEAD, "ref": HEAD_BRANCH, "repo": null },
    "base": { "sha": BASE, "ref": NEW_BASE, "repo": { "full_name": REPO, "owner": { "login": LOGIN } } },
}), false; "deleted_fork")]
fn the_checkout_source_is_the_pull_ref_in_the_base(pull: Value, same_repository: bool) {
    let fake = fake();
    fake.json(PULL, &pull);

    let source = GitHub
        .checkout_source(&connection(&fake, PUBLIC), &change())
        .unwrap();

    assert_eq!(
        source,
        CheckoutSource {
            fetch_ref: PULL_HEAD.to_owned(),
            head_ref: HEAD_BRANCH.to_owned(),
            head_sha: HEAD.to_owned(),
            same_repository,
        }
    );
}
