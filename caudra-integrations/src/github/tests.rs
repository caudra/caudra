use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Value, json};
use test_case::test_case;

use super::GitHub;
use super::pulls::MAX_SIDE_BYTES;
use crate::IntegrationError;
use crate::change_requests::ChangeRequests;
use crate::connection::{Connection, Credential, Host, Secret};
use crate::integration::Integration;
use crate::model::{
    ChangeRequestRef, ChangeRequestState, CheckConclusion, CheckStatus, ChecksSummary, FileStatus,
    ListQuery, Mergeable, RepoRef, ReviewDecision, Side, StateFilter,
};
use crate::testing::{CONNECTION_ID, Fake, TOKEN, TOKEN_FIELD, connection, http};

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
const WHEN: &str = "2026-01-02T03:04:05Z";
const OK: u16 = 200;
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

fn pull_file(name: &str, status: &str, patch: Option<&str>, changes: u64) -> Value {
    json!({
        "filename": name, "previous_filename": null, "status": status,
        "additions": changes, "deletions": 0, "changes": changes, "patch": patch,
    })
}

fn revisions_setup(fake: &Fake, file: Value) {
    fake.json(FILES_PAGE_ONE, &json!([file]));
    fake.json(
        PULL,
        &json!({ "head": { "sha": HEAD }, "base": { "sha": BASE } }),
    );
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
    fake.json(
        PULL,
        &json!({ "head": { "sha": HEAD }, "base": { "sha": BASE } }),
    );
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
