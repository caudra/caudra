use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Value, json};
use test_case::test_case;
use url::Url;

use super::GitHub;
use super::issues::number_in;
use super::pulls::MAX_SIDE_BYTES;
use crate::change_requests::{ChangeRequestReview, ChangeRequests};
use crate::connection::{Connection, Credential, Host, Secret};
use crate::integration::Integration;
use crate::issues::IssueTracker;
use crate::model::{
    ChangeRequestRef, ChangeRequestState, CheckConclusion, CheckStatus, ChecksSummary,
    DraftComment, FileStatus, Issue, ListQuery, MergeMethod, MergeSubmission, Mergeable,
    NewChangeRequest, Page, RepoRef, ReviewDecision, ReviewState, ReviewSubmission, ReviewVerdict,
    Side, StateFilter, TargetState,
};
use crate::testing::{CONNECTION_ID, Fake, TOKEN, TOKEN_FIELD, connection, http};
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
    json!({ "id": id, "author": person(), "body": "Looks good", "createdAt": WHEN, "updatedAt": WHEN, "url": null })
}

fn detail(merge_state: &str, comments_next: Option<&str>) -> Value {
    let mut pull = summary("SUCCESS");
    let extra = json!({
        "body": "Body", "locked": false, "mergeStateStatus": merge_state,
        "viewerCanUpdate": true, "viewerDidAuthor": false,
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
        http(&fake, Duration::ZERO),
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
        http(&fake, Duration::MAX),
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
}

#[test_case(vec![b'a'; MAX_SIDE_BYTES + SPARE], false, true; "past_the_cap")]
#[test_case(vec![b'a', NUL, b'b'], true, false; "binary")]
fn a_side_that_cannot_be_shown_hides_both(new: Vec<u8>, binary: bool, too_large: bool) {
    let fake = fake();
    revisions_setup(&fake, pull_file(CHANGED_PATH, "modified", Some("@@"), 2));
    fake.reply(OLD_CONTENT, OK, &[], OLD_TEXT.as_bytes().to_vec());
    fake.reply(NEW_CONTENT, OK, &[], new);

    let revisions = GitHub
        .file_revisions(&connection(&fake, PUBLIC), &change(), CHANGED_PATH)
        .unwrap();

    assert_eq!((revisions.binary, revisions.too_large), (binary, too_large));
    assert_eq!((revisions.old, revisions.new), (None, None));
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
        http(&fake, Duration::MAX),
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
