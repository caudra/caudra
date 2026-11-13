use std::sync::Arc;

use serde_json::{Value, json};
use test_case::test_case;

use super::issues::INVALID_KEY;
use super::review::{
    CANNOT_MERGE, METHOD_REFUSED, NO_REPLIES, NO_RESOLVING, ONE_LINE_ONLY, RANGES_NEED_FORGEJO_16,
};
use super::version::{NOT_A_FORGE, Server, Version};
use super::{CODEBERG, FORGEJO, Flavor, Forge, GITEA};
use crate::change_requests::{ChangeRequestReview, ChangeRequests};
use crate::connection::{Connection, RequestPolicy};
use crate::integration::{Descriptor, Integration};
use crate::issues::IssueTracker;
use crate::model::{
    ChangeRequestRef, ChangeRequestState, CheckConclusion, CheckStatus, ChecksSummary,
    DraftComment, FileStatus, Involvement, ListQuery, MergeMethod, MergeSubmission, Mergeable,
    NewChangeRequest, RepoRef, ReviewDecision, ReviewState, ReviewSubmission, ReviewVerdict,
    ReviewerOutcome, SearchQuery, SearchState, Side, StateFilter, TargetState,
};
use crate::testing::{Fake, TOKEN, connection};
use crate::transport::Method;
use crate::{IntegrationError, Reason};

const HOST: &str = "forge.example.test";
const REPO: &str = "octo/hello";
const NUMBER: u64 = 7;
const HEAD: &str = "headsha";
const BASE: &str = "basesha";
const MERGE_BASE: &str = "mergebasesha";
const OLD_HEAD: &str = "oldheadsha";
const VIEWER_ID: i64 = 1;
const VIEWER: &str = "octo";
const OTHER_ID: i64 = 2;
const OTHER: &str = "mona";
const AUTHOR_ID: i64 = 5;
const AUTHOR: &str = "ann";
const WHEN: &str = "2026-01-02T03:04:05Z";
const LATER: &str = "2026-01-03T03:04:05+01:00";
const PATH: &str = "src/lib.rs";
const README: &str = "README.md";
const TITLE: &str = "Fix the thing";
const DRAFT_TITLE: &str = "WIP: Fix the thing";
const BODY: &str = "Looks fine";
const AUTHORIZATION: &str = "authorization";
const GITEA_ANSWER: &str = "1.24.3";
const FORGEJO_ANSWER: &str = "16.0.6+gitea-1.22.0";
const NEWEST_GITEA: &str = "28.3.0";
const OK: u16 = 200;
const NOT_ALLOWED: u16 = 405;
const CONFLICT: u16 = 409;
const HEAD_OUT_OF_DATE: &str = "head out of date";
const LINK: &str = "link";
const TOTAL_COUNT: &str = "x-total-count";

fn api(host: &str) -> String {
    format!("https://{host}/api/v1")
}

fn repo_api(host: &str) -> String {
    format!("{}/repos/{REPO}", api(host))
}

fn pull_api(host: &str) -> String {
    format!("{}/pulls/{NUMBER}", repo_api(host))
}

fn forge(flavor: Flavor) -> Forge {
    match flavor {
        Flavor::Gitea => Forge::new(&GITEA, flavor, RequestPolicy::DEFAULT),
        Flavor::Forgejo => Forge::new(&FORGEJO, flavor, RequestPolicy::DEFAULT),
    }
}

fn setup(host: &str) -> (Arc<Fake>, Connection) {
    let fake = Arc::new(Fake::default());
    let connection = connection(&fake, host);
    (fake, connection)
}

/// A server at `host` that runs `version`, as `/api/v1/version` says.
fn serving(host: &str, version: &str) -> (Arc<Fake>, Connection) {
    let (fake, connection) = setup(host);
    fake.json(
        &format!("{}/version", api(host)),
        &json!({ "version": version }),
    );
    (fake, connection)
}

fn change() -> ChangeRequestRef {
    ChangeRequestRef {
        repo: RepoRef::parse(REPO).unwrap(),
        number: NUMBER,
    }
}

fn user(id: i64, login: &str) -> Value {
    json!({ "id": id, "login": login, "full_name": login.to_uppercase(), "html_url": format!("https://{HOST}/{login}") })
}

fn repository() -> Value {
    json!({
        "full_name": REPO, "default_branch": "main",
        "permissions": { "admin": false, "push": true, "pull": true },
        "clone_url": format!("https://{HOST}/{REPO}.git"), "ssh_url": format!("git@{HOST}:{REPO}.git"),
        "allow_merge_commits": true, "allow_rebase": false, "allow_rebase_explicit": true,
        "allow_squash_merge": true, "default_merge_style": "squash",
    })
}

fn pull_request(title: &str, author: Value) -> Value {
    json!({
        "number": NUMBER, "title": title, "html_url": format!("https://{HOST}/{REPO}/pulls/{NUMBER}"),
        "state": "open", "merged": false, "draft": false, "user": author,
        "head": { "ref": "feature", "sha": HEAD, "repo": { "full_name": REPO } },
        "base": { "ref": "main", "sha": BASE, "repo": repository() },
        "created_at": WHEN, "updated_at": WHEN, "comments": 1,
        "additions": 3, "deletions": 1, "changed_files": 2,
        "labels": [{ "name": "bug", "color": "ee0701", "description": "" }],
        "body": "Text", "mergeable": true, "merge_base": MERGE_BASE, "is_locked": false,
        "requested_reviewers": [user(3, "hubot")], "requested_reviewers_teams": null,
    })
}

fn review(id: u64, state: &str, commit: &str, comments: u64) -> Value {
    json!({
        "id": id, "user": user(OTHER_ID, OTHER), "state": state, "body": "", "commit_id": commit,
        "stale": false, "dismissed": false, "comments_count": comments, "submitted_at": WHEN,
    })
}

fn review_comment(id: u64, position: u64, original_position: u64, extra: u64) -> Value {
    json!({
        "id": id, "user": user(OTHER_ID, OTHER), "body": format!("comment {id}"), "path": README,
        "position": position, "original_position": original_position, "extra_lines_count": extra,
        "commit_id": "blamesha", "original_commit_id": "", "resolver": null,
        "html_url": format!("https://{HOST}/{REPO}/pulls/{NUMBER}#issuecomment-{id}"),
        "created_at": if id == 13 { LATER } else { WHEN }, "updated_at": WHEN,
    })
}

fn sent_to(fake: &Fake, method: Method, url: &str) -> Vec<Value> {
    fake.sent()
        .into_iter()
        .filter(|sent| sent.method == method && sent.url == url)
        .map(|sent| sent.body.unwrap_or(Value::Null))
        .collect()
}

fn writes(fake: &Fake) -> Vec<(Method, String)> {
    fake.sent()
        .into_iter()
        .filter(|sent| sent.method != Method::Get)
        .map(|sent| (sent.method, sent.url))
        .collect()
}

fn asked(fake: &Fake, url: &str) -> bool {
    fake.sent().iter().any(|sent| sent.url == url)
}

#[test]
fn the_token_goes_in_the_authorization_header() {
    let (fake, connection) = serving(HOST, FORGEJO_ANSWER);
    fake.json(
        &format!("https://{HOST}/api/forgejo/v1/version"),
        &json!({ "version": FORGEJO_ANSWER }),
    );
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));

    let account = forge(Flavor::Forgejo).probe(&connection).unwrap();

    assert_eq!(account.login, VIEWER);
    for sent in fake.sent() {
        assert_eq!(sent.credential_header, AUTHORIZATION);
        assert_eq!(sent.authorization, Some(format!("token {TOKEN}")));
    }
}

#[test_case(Flavor::Gitea, &GITEA, Flavor::Gitea, None; "gitea_as_gitea")]
#[test_case(Flavor::Gitea, &FORGEJO, Flavor::Forgejo, Some("This server runs Gitea. Connect it as Gitea"); "gitea_as_forgejo")]
#[test_case(Flavor::Gitea, &CODEBERG, Flavor::Forgejo, Some("This server runs Gitea. Connect it as Gitea"); "gitea_as_codeberg")]
#[test_case(Flavor::Forgejo, &GITEA, Flavor::Gitea, Some("This server runs Forgejo. Connect it as Forgejo"); "forgejo_as_gitea")]
#[test_case(Flavor::Forgejo, &FORGEJO, Flavor::Forgejo, None; "forgejo_as_forgejo")]
#[test_case(Flavor::Forgejo, &CODEBERG, Flavor::Forgejo, None; "forgejo_as_codeberg")]
fn the_probe_connects_only_the_product_the_server_runs(
    runs: Flavor,
    descriptor: &'static Descriptor,
    expects: Flavor,
    refusal: Option<&str>,
) {
    let (fake, connection) = setup(HOST);
    let answer = match runs {
        Flavor::Gitea => GITEA_ANSWER,
        Flavor::Forgejo => FORGEJO_ANSWER,
    };
    fake.json(
        &format!("{}/version", api(HOST)),
        &json!({ "version": answer }),
    );
    if runs == Flavor::Forgejo {
        fake.json(
            &format!("https://{HOST}/api/forgejo/v1/version"),
            &json!({ "version": answer }),
        );
    }
    let user_url = format!("{}/user", api(HOST));
    fake.json(&user_url, &user(VIEWER_ID, VIEWER));
    let integration = Forge::new(descriptor, expects, RequestPolicy::DEFAULT);

    let probed = integration.probe(&connection);

    match refusal {
        None => assert_eq!(probed.unwrap().login, VIEWER),
        Some(refusal) => {
            assert_eq!(probed, Err(IntegrationError::Invalid(refusal.to_owned())));
            assert!(!asked(&fake, &user_url));
        }
    }
}

#[test_case(None; "no_version_route")]
#[test_case(Some(b"<html>Sign in</html>".as_slice()); "a_web_page")]
#[test_case(Some(br#"{"message":"hello"}"#.as_slice()); "json_without_a_version")]
fn a_server_that_is_no_forge_is_refused(answer: Option<&[u8]>) {
    let (fake, connection) = setup(HOST);
    if let Some(answer) = answer {
        fake.reply(&format!("{}/version", api(HOST)), OK, &[], answer.to_vec());
    }

    let probed = forge(Flavor::Forgejo).probe(&connection);

    assert_eq!(
        probed,
        Err(IntegrationError::Invalid(NOT_A_FORGE.to_owned()))
    );
}

#[test]
fn a_refused_token_never_repeats_what_the_server_said() {
    let (fake, connection) = setup(HOST);
    fake.reply(
        &format!("{}/version", api(HOST)),
        401,
        &[],
        json!({ "message": format!("access token does not exist [sha: {TOKEN}]") })
            .to_string()
            .into_bytes(),
    );

    let error = forge(Flavor::Forgejo).probe(&connection).unwrap_err();

    assert_eq!(error.reason(), Reason::Unauthorized);
    assert!(!error.to_string().contains(TOKEN), "{error}");
}

#[test]
fn a_refusal_that_is_not_json_names_the_host() {
    let (fake, connection) = setup(HOST);
    fake.reply(
        &pull_api(HOST),
        403,
        &[],
        b"<html>Forbidden</html>".to_vec(),
    );

    let error = forge(Flavor::Forgejo)
        .checkout_source(&connection, &change())
        .unwrap_err();

    assert_eq!(
        error,
        IntegrationError::Forbidden(format!("{HOST} refused the request"))
    );
}

#[test_case("1.24.3", Some((1, 24, 3)); "gitea_1")]
#[test_case("28.3.0", Some((28, 3, 0)); "gitea_28")]
#[test_case("29.0.0+dev-160-g55186ca39b", Some((29, 0, 0)); "gitea_dev")]
#[test_case("16.0.6+gitea-1.22.0", Some((16, 0, 6)); "forgejo")]
#[test_case("17.0.0-100-2254cb0+gitea-1.22.0", Some((17, 0, 0)); "codeberg")]
#[test_case("1.27", Some((1, 27, 0)); "no_patch")]
#[test_case("v1.24.3", None; "prefixed")]
#[test_case("1.2.3.4", None; "too_many_parts")]
#[test_case("", None; "empty")]
fn a_version_reads_its_release(text: &str, release: Option<(u32, u32, u32)>) {
    assert_eq!(
        Version::parse(text),
        release.map(|(major, minor, patch)| Version::new(major, minor, patch))
    );
}

#[test_case(Flavor::Gitea, "1.25.2", false, false, false; "gitea_1_25")]
#[test_case(Flavor::Gitea, "1.26.0", false, true, false; "gitea_1_26")]
#[test_case(Flavor::Gitea, "1.27.1", true, true, false; "gitea_1_27")]
#[test_case(Flavor::Gitea, "28.3.0", true, true, false; "gitea_28")]
#[test_case(Flavor::Forgejo, "15.0.2", false, false, false; "forgejo_15")]
#[test_case(Flavor::Forgejo, "16.0.6+gitea-1.22.0", false, false, true; "forgejo_16")]
#[test_case(Flavor::Forgejo, "17.0.0-100-2254cb0+gitea-1.22.0", false, false, true; "codeberg_17")]
#[test_case(Flavor::Forgejo, "18.0.0", true, true, true; "forgejo_18")]
fn a_version_offers_its_routes(
    flavor: Flavor,
    version: &str,
    replies: bool,
    resolves: bool,
    ranges: bool,
) {
    let server = Server {
        flavor,
        version: Version::parse(version).unwrap(),
    };

    assert_eq!(
        (
            server.replies(),
            server.resolves(),
            server.comments_on_ranges()
        ),
        (replies, resolves, ranges)
    );
}

fn thread_fixture(host: &str, version: &str) -> (Arc<Fake>, Connection) {
    let (fake, connection) = serving(host, version);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    fake.json(&format!("{}/user", api(host)), &user(VIEWER_ID, VIEWER));
    let reviews = format!("{}/reviews", pull_api(host));
    fake.json(
        &format!("{reviews}?limit=50&page=1"),
        &json!([
            review(2, "COMMENT", HEAD, 4),
            review(3, "PENDING", HEAD, 1),
            review(4, "COMMENT", OLD_HEAD, 1),
        ]),
    );
    fake.json(
        &format!("{reviews}/2/comments"),
        &json!([
            review_comment(13, 3, 0, 0),
            review_comment(10, 3, 0, 0),
            review_comment(11, 2, 0, 2),
            review_comment(12, 0, 1, 0),
        ]),
    );
    fake.json(
        &format!("{reviews}/4/comments"),
        &json!([review_comment(14, 9, 0, 0)]),
    );
    (fake, connection)
}

#[test_case(Flavor::Gitea, "gitea125.example.test", "1.25.0", false, false; "gitea_1_25")]
#[test_case(Flavor::Gitea, "gitea126.example.test", "1.26.0", false, true; "gitea_1_26")]
#[test_case(Flavor::Gitea, "gitea127.example.test", "1.27.0", true, true; "gitea_1_27")]
#[test_case(Flavor::Forgejo, "forgejo16.example.test", "16.0.6+gitea-1.22.0", false, false; "forgejo_16")]
#[test_case(Flavor::Forgejo, "forgejo18.example.test", "18.0.0", true, true; "forgejo_18")]
fn a_thread_offers_what_the_version_has(
    flavor: Flavor,
    host: &str,
    version: &str,
    can_reply: bool,
    can_resolve: bool,
) {
    let (_fake, connection) = thread_fixture(host, version);

    let threads = forge(flavor).threads(&connection, &change()).unwrap();

    assert!(
        threads
            .iter()
            .all(|thread| (thread.can_reply, thread.can_resolve) == (can_reply, can_resolve))
    );
}

#[test]
fn line_comments_group_into_threads_by_the_lines_they_point_at() {
    let (fake, connection) = thread_fixture("threads.example.test", FORGEJO_ANSWER);

    let threads = forge(Flavor::Forgejo)
        .threads(&connection, &change())
        .unwrap();

    let shapes: Vec<_> = threads
        .iter()
        .map(|thread| {
            (
                thread.id.as_str(),
                thread.side,
                thread.start_line,
                thread.line,
                thread.outdated,
                thread
                    .comments
                    .iter()
                    .map(|comment| comment.id.as_str())
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        shapes,
        [
            ("10", Side::New, None, Some(3), false, vec!["10", "13"]),
            ("11", Side::New, Some(2), Some(4), false, vec!["11"]),
            ("12", Side::Old, None, Some(1), false, vec!["12"]),
            ("14", Side::New, None, Some(9), true, vec!["14"]),
        ]
    );
    assert!(!asked(
        &fake,
        &format!("{}/reviews/3/comments", pull_api("threads.example.test"))
    ));
}

fn draft(line: u64, start_line: Option<u64>, side: Side, body: &str) -> DraftComment {
    DraftComment {
        path: README.to_owned(),
        line,
        side,
        start_line,
        body: body.to_owned(),
    }
}

#[test_case(Flavor::Gitea, "range-gitea.example.test", NEWEST_GITEA, ONE_LINE_ONLY; "gitea")]
#[test_case(Flavor::Forgejo, "range-forgejo15.example.test", "15.0.0", RANGES_NEED_FORGEJO_16; "forgejo_15")]
fn a_range_the_server_cannot_anchor_is_refused_before_sending(
    flavor: Flavor,
    host: &str,
    version: &str,
    refusal: &str,
) {
    let (fake, connection) = serving(host, version);

    let error = forge(flavor)
        .submit_review(
            &connection,
            &change(),
            &ReviewSubmission {
                verdict: ReviewVerdict::Approve,
                body: BODY.to_owned(),
                comments: vec![draft(4, Some(2), Side::New, BODY)],
            },
        )
        .unwrap_err();

    assert_eq!(error, IntegrationError::Unsupported(refusal.to_owned()));
    assert!(writes(&fake).is_empty());
}

#[test]
fn a_review_sends_every_comment_and_the_verdict_at_once() {
    let host = "review-forgejo16.example.test";
    let (fake, connection) = serving(host, FORGEJO_ANSWER);
    let reviews = format!("{}/reviews", pull_api(host));
    fake.method_reply(
        Method::Post,
        &reviews,
        OK,
        &review(5, "REQUEST_CHANGES", HEAD, 3),
    );

    let review = forge(Flavor::Forgejo)
        .submit_review(
            &connection,
            &change(),
            &ReviewSubmission {
                verdict: ReviewVerdict::RequestChanges,
                body: BODY.to_owned(),
                comments: vec![
                    draft(4, Some(2), Side::New, "range"),
                    draft(3, None, Side::New, "single"),
                    draft(1, Some(1), Side::Old, "old"),
                ],
            },
        )
        .unwrap();

    assert_eq!(review.state, ReviewState::ChangesRequested);
    assert_eq!(
        sent_to(&fake, Method::Post, &reviews),
        [json!({
            "event": "REQUEST_CHANGES", "body": BODY,
            "comments": [
                { "path": README, "body": "range", "new_position": 2, "extra_lines_count": 2 },
                { "path": README, "body": "single", "new_position": 3 },
                { "path": README, "body": "old", "old_position": 1 },
            ],
        })]
    );
}

#[test_case(ReviewVerdict::Approve, "APPROVED"; "approve")]
#[test_case(ReviewVerdict::Comment, "COMMENT"; "comment")]
fn a_single_line_review_names_its_verdict(verdict: ReviewVerdict, event: &str) {
    let (fake, connection) = setup(HOST);
    let reviews = format!("{}/reviews", pull_api(HOST));
    fake.method_reply(Method::Post, &reviews, OK, &review(5, event, HEAD, 1));

    forge(Flavor::Gitea)
        .submit_review(
            &connection,
            &change(),
            &ReviewSubmission {
                verdict,
                body: BODY.to_owned(),
                comments: vec![draft(3, Some(3), Side::New, BODY)],
            },
        )
        .unwrap();

    assert_eq!(sent_to(&fake, Method::Post, &reviews)[0]["event"], event);
}

fn merge_submission(method: MergeMethod) -> MergeSubmission {
    MergeSubmission {
        method,
        title: Some(TITLE.to_owned()),
        message: Some(BODY.to_owned()),
        expected_head_sha: HEAD.to_owned(),
    }
}

#[test_case(Flavor::Forgejo, "merge-forgejo.example.test", FORGEJO_ANSWER, MergeMethod::Squash, json!({
    "Do": "squash", "MergeTitleField": TITLE, "MergeMessageField": BODY, "head_commit_id": HEAD,
    "delete_branch_after_merge": false, "merge_when_checks_succeed": false,
}); "forgejo_squash")]
#[test_case(Flavor::Gitea, "merge-gitea125.example.test", "1.25.0", MergeMethod::Rebase, json!({
    "Do": "rebase-merge", "MergeTitleField": TITLE, "MergeMessageField": BODY, "head_commit_id": HEAD,
    "delete_branch_after_merge": false, "merge_when_checks_succeed": false,
}); "older_gitea_rebase")]
#[test_case(Flavor::Gitea, "merge-gitea28.example.test", NEWEST_GITEA, MergeMethod::Merge, json!({
    "do": "merge", "merge_title_field": TITLE, "merge_message_field": BODY, "head_commit_id": HEAD,
    "delete_branch_after_merge": false, "merge_when_checks_succeed": false,
}); "newer_gitea_merge")]
fn a_merge_names_the_head_and_keeps_the_branch(
    flavor: Flavor,
    host: &str,
    version: &str,
    method: MergeMethod,
    body: Value,
) {
    let (fake, connection) = serving(host, version);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    let merge = format!("{}/merge", pull_api(host));
    fake.method_reply(Method::Post, &merge, OK, &Value::Null);

    forge(flavor)
        .merge(&connection, &change(), &merge_submission(method))
        .unwrap();

    assert_eq!(sent_to(&fake, Method::Post, &merge), [body]);
}

#[test_case(CONFLICT, json!({ "message": HEAD_OUT_OF_DATE }), HEAD_OUT_OF_DATE; "head_moved")]
#[test_case(NOT_ALLOWED, json!({ "message": "" }), CANNOT_MERGE; "not_mergeable")]
fn a_refused_merge_is_a_conflict(status: u16, answer: Value, message: &str) {
    let host = "merge-refused.example.test";
    let (fake, connection) = serving(host, FORGEJO_ANSWER);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    fake.method_reply(
        Method::Post,
        &format!("{}/merge", pull_api(host)),
        status,
        &answer,
    );

    let error = forge(Flavor::Forgejo)
        .merge(
            &connection,
            &change(),
            &merge_submission(MergeMethod::Merge),
        )
        .unwrap_err();

    assert_eq!(error, IntegrationError::Conflict(message.to_owned()));
}

#[test]
fn a_merge_the_repository_does_not_allow_sends_nothing() {
    let (fake, connection) = setup(HOST);
    let mut pull = pull_request(TITLE, user(OTHER_ID, OTHER));
    pull["base"]["repo"]["allow_squash_merge"] = json!(false);
    fake.json(&pull_api(HOST), &pull);

    let error = forge(Flavor::Forgejo)
        .merge(
            &connection,
            &change(),
            &merge_submission(MergeMethod::Squash),
        )
        .unwrap_err();

    assert_eq!(error, IntegrationError::Invalid(METHOD_REFUSED.to_owned()));
    assert!(writes(&fake).is_empty());
}

#[test_case(NOT_ALLOWED; "method_not_allowed")]
#[test_case(404; "not_found")]
fn a_reply_route_the_server_lacks_is_unsupported(status: u16) {
    let host = format!("reply{status}.example.test");
    let (fake, connection) = serving(&host, "1.27.0");
    fake.reply(
        &format!("{}/comments/10/replies", pull_api(&host)),
        status,
        &[],
        Vec::new(),
    );

    let error = forge(Flavor::Gitea)
        .reply(&connection, &change(), "10", BODY)
        .unwrap_err();

    assert_eq!(error, IntegrationError::Unsupported(NO_REPLIES.to_owned()));
}

#[test]
fn a_reply_goes_to_the_threads_first_comment() {
    let host = "reply.example.test";
    let (fake, connection) = serving(host, "1.27.0");
    let replies = format!("{}/comments/10/replies", pull_api(host));
    fake.method_reply(Method::Post, &replies, 201, &review_comment(15, 3, 0, 0));

    let comment = forge(Flavor::Gitea)
        .reply(&connection, &change(), "10", BODY)
        .unwrap();

    assert_eq!((comment.id.as_str(), comment.can_edit), ("15", true));
    assert_eq!(
        sent_to(&fake, Method::Post, &replies),
        [json!({ "body": BODY })]
    );
}

#[test_case(true, "resolve"; "resolve")]
#[test_case(false, "unresolve"; "unresolve")]
fn resolving_marks_the_threads_first_comment(resolved: bool, action: &str) {
    let host = format!("{action}.example.test");
    let (fake, connection) = serving(&host, "1.26.0");
    let url = format!("{}/pulls/comments/10/{action}", repo_api(&host));
    fake.reply(&url, 204, &[], Vec::new());

    forge(Flavor::Gitea)
        .set_resolved(&connection, &change(), "10", resolved)
        .unwrap();

    assert_eq!(writes(&fake), [(Method::Post, url)]);
}

#[test_case(Flavor::Forgejo, "threads-forgejo17.example.test", "17.0.0-100-2254cb0+gitea-1.22.0"; "codeberg")]
#[test_case(Flavor::Gitea, "threads-gitea125.example.test", "1.25.0"; "older_gitea")]
fn thread_writes_an_older_server_lacks_send_nothing(flavor: Flavor, host: &str, version: &str) {
    let (fake, connection) = serving(host, version);
    let integration = forge(flavor);

    let replied = integration.reply(&connection, &change(), "10", BODY);
    let resolved = integration.set_resolved(&connection, &change(), "10", true);

    assert_eq!(
        replied,
        Err(IntegrationError::Unsupported(NO_REPLIES.to_owned()))
    );
    assert_eq!(
        resolved,
        Err(IntegrationError::Unsupported(NO_RESOLVING.to_owned()))
    );
    assert!(writes(&fake).is_empty());
}

#[test_case(Flavor::Forgejo, "pulls?state=all&sort=recentupdate&head=feature&limit=50&page=1"; "forgejo_filters_by_head")]
#[test_case(Flavor::Gitea, "pulls?state=all&sort=recentupdate&limit=50&page=1"; "gitea_filters_here")]
fn a_branch_lists_only_its_pull_requests(flavor: Flavor, path: &str) {
    let (fake, connection) = setup(HOST);
    let mut other = pull_request(TITLE, user(OTHER_ID, OTHER));
    other["number"] = json!(8);
    other["head"]["ref"] = json!("other");
    let listed = match flavor {
        Flavor::Forgejo => json!([pull_request(TITLE, user(OTHER_ID, OTHER))]),
        Flavor::Gitea => json!([pull_request(TITLE, user(OTHER_ID, OTHER)), other]),
    };
    fake.json(&format!("{}/{path}", repo_api(HOST)), &listed);

    let page = forge(flavor)
        .list(
            &connection,
            &RepoRef::parse(REPO).unwrap(),
            &ListQuery {
                state: StateFilter::All,
                branch: Some("feature".to_owned()),
                cursor: None,
            },
        )
        .unwrap();

    let numbers: Vec<u64> = page.items.iter().map(|change| change.number).collect();
    assert_eq!(numbers, [NUMBER]);
    assert_eq!(page.next_cursor, None);
}

#[test_case(&[(LINK, "<https://forge.example.test/api/v1/repos/octo/hello/pulls?page=2>; rel=\"next\"")], Some("2"); "link_names_a_next_page")]
#[test_case(&[(LINK, "<https://forge.example.test/api/v1/repos/octo/hello/pulls?page=1>; rel=\"prev\"")], None; "link_without_a_next_page")]
#[test_case(&[(TOTAL_COUNT, "120")], Some("2"); "total_beyond_this_page")]
#[test_case(&[(TOTAL_COUNT, "1")], None; "total_reached")]
fn a_list_pages_as_the_server_says(headers: &[(&str, &str)], next: Option<&str>) {
    let (fake, connection) = setup(HOST);
    fake.reply(
        &format!(
            "{}/pulls?state=open&sort=recentupdate&limit=50&page=1",
            repo_api(HOST)
        ),
        OK,
        headers,
        json!([pull_request(DRAFT_TITLE, user(OTHER_ID, OTHER))])
            .to_string()
            .into_bytes(),
    );

    let page = forge(Flavor::Forgejo)
        .list(
            &connection,
            &RepoRef::parse(REPO).unwrap(),
            &ListQuery::default(),
        )
        .unwrap();

    assert_eq!(page.next_cursor.as_deref(), next);
    assert!(page.items[0].draft);
}

#[test]
fn the_detail_reads_permissions_reviews_and_how_far_behind_it_is() {
    let host = "detail.example.test";
    let (fake, connection) = serving(host, "1.26.0");
    fake.json(
        &pull_api(host),
        &pull_request(TITLE, user(AUTHOR_ID, AUTHOR)),
    );
    fake.json(&format!("{}/user", api(host)), &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{}/issues/{NUMBER}/comments", repo_api(host)),
        &json!([{ "id": 30, "user": user(VIEWER_ID, VIEWER), "body": "Hi", "created_at": WHEN, "updated_at": WHEN, "html_url": "" }]),
    );
    let mut approval = review(6, "APPROVED", HEAD, 0);
    approval["user"] = user(4, "ada");
    fake.json(
        &format!("{}/reviews?limit=50&page=1", pull_api(host)),
        &json!([
            review(5, "REQUEST_CHANGES", HEAD, 0),
            approval,
            review(7, "COMMENT", HEAD, 0)
        ]),
    );
    fake.json(
        &format!("{}/commits/{HEAD}/status", repo_api(host)),
        &json!({ "state": "failure", "statuses": [] }),
    );
    fake.json(
        &format!("{}/compare/{HEAD}...{BASE}", repo_api(host)),
        &json!({ "total_commits": 3 }),
    );

    let detail = forge(Flavor::Gitea).get(&connection, &change()).unwrap();

    let reviewers: Vec<_> = detail
        .reviewers
        .iter()
        .map(|reviewer| (reviewer.participant.login.as_str(), reviewer.outcome))
        .collect();
    assert_eq!(
        reviewers,
        [
            (OTHER, ReviewerOutcome::ChangesRequested),
            ("ada", ReviewerOutcome::Approved),
            ("hubot", ReviewerOutcome::Requested),
        ]
    );
    assert_eq!(
        detail.summary.review_decision,
        Some(ReviewDecision::ChangesRequested)
    );
    assert_eq!(detail.summary.checks, Some(ChecksSummary::Failure));
    assert_eq!(detail.behind_by, Some(3));
    assert_eq!(detail.mergeable, Mergeable::Clean);
    assert_eq!(
        detail.merge_methods,
        Some(vec![
            MergeMethod::Squash,
            MergeMethod::Merge,
            MergeMethod::Rebase
        ])
    );
    assert!(detail.permissions.merge && detail.permissions.resolve);
    assert!(detail.viewer.can_merge && !detail.viewer.is_author);
    assert_eq!(detail.verdicts, None);
    assert!(detail.comments_list[0].can_edit);
    assert_eq!(detail.reviews.len(), 3);
    assert_eq!(detail.summary.labels[0].color.as_deref(), Some("ee0701"));
}

#[test]
fn the_author_may_only_comment_on_their_own_pull_request() {
    let host = "detail-author.example.test";
    let (fake, connection) = serving(host, FORGEJO_ANSWER);
    let mut pull = pull_request(DRAFT_TITLE, user(VIEWER_ID, VIEWER));
    pull["mergeable"] = json!(false);
    fake.json(&pull_api(host), &pull);
    fake.json(&format!("{}/user", api(host)), &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{}/issues/{NUMBER}/comments", repo_api(host)),
        &json!([]),
    );
    fake.json(
        &format!("{}/reviews?limit=50&page=1", pull_api(host)),
        &json!([]),
    );

    let detail = forge(Flavor::Forgejo).get(&connection, &change()).unwrap();

    assert_eq!(detail.verdicts, Some(vec![ReviewVerdict::Comment]));
    assert!(detail.viewer.is_author && !detail.permissions.resolve);
    assert!(detail.summary.draft);
    assert_eq!(detail.mergeable, Mergeable::Blocked);
    assert_eq!(detail.behind_by, None);
}

const DIFF: &str = "diff --git a/README.md b/README.md\n\
index 1..2 100644\n\
--- a/README.md\n\
+++ b/README.md\n\
@@ -1 +1 @@\n\
-old\n\
+new\n\
diff --git a/logo.png b/logo.png\n\
new file mode 100644\n\
Binary files /dev/null and b/logo.png differ\n\
diff --git a/src/old.rs b/src/lib.rs\n\
similarity index 100%\n\
rename from src/old.rs\n\
rename to src/lib.rs\n";

fn files_fixture(host: &str) -> Arc<Fake> {
    let (fake, _) = setup(host);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    fake.json(
        &format!("{}/files?limit=50&page=1", pull_api(host)),
        &json!([
            { "filename": README, "status": "changed", "additions": 1, "deletions": 1 },
            { "filename": "logo.png", "status": "added", "additions": 0, "deletions": 0 },
            { "filename": PATH, "previous_filename": "src/old.rs", "status": "renamed", "additions": 0, "deletions": 0 },
        ]),
    );
    fake
}

#[test]
fn files_carry_a_revision_of_their_own_change() {
    let fake = files_fixture(HOST);
    fake.reply(
        &format!("{}/pulls/{NUMBER}.diff", repo_api(HOST)),
        OK,
        &[],
        DIFF.as_bytes().to_vec(),
    );
    let connection = connection(&fake, HOST);

    let files = forge(Flavor::Forgejo)
        .files(&connection, &change())
        .unwrap();

    let shapes: Vec<_> = files
        .items
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.status,
                file.previous_path.as_deref(),
                file.binary,
            )
        })
        .collect();
    assert_eq!(
        shapes,
        [
            (README, FileStatus::Modified, None, false),
            ("logo.png", FileStatus::Added, None, true),
            (PATH, FileStatus::Renamed, Some("src/old.rs"), false),
        ]
    );
    let revisions: Vec<_> = files
        .items
        .iter()
        .map(|file| file.revision.clone())
        .collect();
    assert!(revisions.iter().all(Option::is_some));
    assert_ne!(revisions[0], revisions[2]);
    assert!(!files.truncated);
}

#[test]
fn a_file_revision_moves_only_when_its_own_section_does() {
    let revision = |diff: &str| {
        let fake = files_fixture(HOST);
        fake.reply(
            &format!("{}/pulls/{NUMBER}.diff", repo_api(HOST)),
            OK,
            &[],
            diff.as_bytes().to_vec(),
        );
        forge(Flavor::Forgejo)
            .files(&connection(&fake, HOST), &change())
            .unwrap()
            .items
            .into_iter()
            .map(|file| file.revision)
            .collect::<Vec<_>>()
    };

    let before = revision(DIFF);
    let after = revision(&DIFF.replace("+new", "+newer"));

    assert_ne!(before[0], after[0]);
    assert_eq!(before[1..], after[1..]);
}

#[test]
fn file_revisions_read_the_merge_base_and_the_head() {
    let fake = files_fixture(HOST);
    let raw = |path: &str, sha: &str| format!("{}/raw/{path}?ref={sha}", repo_api(HOST));
    fake.reply(&raw(README, MERGE_BASE), OK, &[], b"old\n".to_vec());
    fake.reply(&raw(README, HEAD), OK, &[], b"new\n".to_vec());
    let connection = connection(&fake, HOST);

    let revisions = forge(Flavor::Gitea)
        .file_revisions(&connection, &change(), README)
        .unwrap();

    assert_eq!(
        (revisions.old.as_deref(), revisions.new.as_deref()),
        (Some("old\n"), Some("new\n"))
    );
}

#[test]
fn a_renamed_file_reads_its_old_side_at_its_old_path() {
    let fake = files_fixture(HOST);
    let raw = |path: &str, sha: &str| format!("{}/raw/{path}?ref={sha}", repo_api(HOST));
    fake.reply(&raw("src/old.rs", MERGE_BASE), OK, &[], b"same\n".to_vec());
    fake.reply(&raw(PATH, HEAD), OK, &[], b"same\n".to_vec());
    let connection = connection(&fake, HOST);

    let revisions = forge(Flavor::Forgejo)
        .file_revisions(&connection, &change(), PATH)
        .unwrap();

    assert_eq!(revisions.old, revisions.new);
    assert!(revisions.old.is_some());
}

#[test_case("../etc/passwd"; "parent")]
#[test_case("src//lib.rs"; "empty_segment")]
fn a_path_outside_the_repository_is_refused(path: &str) {
    let (fake, connection) = setup(HOST);

    let error = forge(Flavor::Forgejo)
        .file_revisions(&connection, &change(), path)
        .unwrap_err();

    assert_eq!(error.reason(), Reason::Invalid);
    assert!(fake.sent().is_empty());
}

#[test_case(Flavor::Gitea, "checks-gitea28.example.test", NEWEST_GITEA, true; "gitea_lists_waiting_runs")]
#[test_case(Flavor::Forgejo, "checks-forgejo.example.test", FORGEJO_ANSWER, false; "forgejo_has_no_approval")]
fn checks_come_from_the_heads_statuses(flavor: Flavor, host: &str, version: &str, runs: bool) {
    let (fake, connection) = serving(host, version);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    fake.json(
        &format!("{}/commits/{HEAD}/status", repo_api(host)),
        &json!({ "state": "pending", "statuses": [
            { "context": "ci/build", "status": "success", "description": "Built", "target_url": "https://ci.example.test/1", "created_at": WHEN, "updated_at": WHEN },
            { "context": "ci/lint", "status": "pending", "description": "", "target_url": "", "created_at": WHEN, "updated_at": WHEN },
        ] }),
    );
    let runs_url = format!(
        "{}/actions/runs?head_sha={HEAD}&exclude_pull_requests=true",
        repo_api(host)
    );
    fake.json(
        &runs_url,
        &json!({ "workflow_runs": [
            { "display_title": "CI", "path": "ci.yml", "status": "waiting", "html_url": "https://forge.example.test/run/1" },
            { "display_title": "Done", "path": "done.yml", "status": "completed" },
        ] }),
    );

    let checks = forge(flavor).checks(&connection, &change()).unwrap();

    let shapes: Vec<_> = checks
        .iter()
        .map(|check| (check.name.as_str(), check.status, check.conclusion))
        .collect();
    let mut expected = vec![
        (
            "ci/build",
            CheckStatus::Completed,
            Some(CheckConclusion::Success),
        ),
        ("ci/lint", CheckStatus::InProgress, None),
    ];
    if runs {
        expected.push((
            "CI",
            CheckStatus::Queued,
            Some(CheckConclusion::ActionRequired),
        ));
    }
    assert_eq!(shapes, expected);
    assert_eq!(asked(&fake, &runs_url), runs);
}

#[test]
fn a_comment_goes_to_the_conversation() {
    let (fake, connection) = setup(HOST);
    let comments = format!("{}/issues/{NUMBER}/comments", repo_api(HOST));
    fake.method_reply(
        Method::Post,
        &comments,
        201,
        &json!({ "id": 40, "user": user(VIEWER_ID, VIEWER), "body": BODY, "created_at": WHEN, "updated_at": WHEN, "html_url": "https://forge.example.test/c/40" }),
    );

    let comment = forge(Flavor::Forgejo)
        .comment(&connection, &change(), BODY)
        .unwrap();

    assert!(comment.can_edit);
    assert_eq!(
        sent_to(&fake, Method::Post, &comments),
        [json!({ "body": BODY })]
    );
}

#[test_case(TargetState::Closed, TITLE, Some(json!({ "state": "closed" })); "close")]
#[test_case(TargetState::Open, TITLE, Some(json!({ "state": "open" })); "reopen")]
#[test_case(TargetState::Draft, TITLE, Some(json!({ "title": DRAFT_TITLE })); "draft")]
#[test_case(TargetState::Ready, DRAFT_TITLE, Some(json!({ "title": TITLE })); "ready")]
#[test_case(TargetState::Draft, DRAFT_TITLE, None; "already_draft")]
fn a_state_change_patches_the_pull_request(state: TargetState, title: &str, body: Option<Value>) {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull_request(title, user(OTHER_ID, OTHER)));
    fake.method_reply(Method::Patch, &pull_api(HOST), OK, &json!({}));

    forge(Flavor::Gitea)
        .set_state(&connection, &change(), state)
        .unwrap();

    assert_eq!(
        sent_to(&fake, Method::Patch, &pull_api(HOST)),
        body.into_iter().collect::<Vec<_>>()
    );
}

#[test]
fn a_draft_opens_with_the_wip_prefix() {
    let (fake, connection) = setup(HOST);
    let pulls = format!("{}/pulls", repo_api(HOST));
    fake.method_reply(
        Method::Post,
        &pulls,
        201,
        &pull_request(DRAFT_TITLE, user(VIEWER_ID, VIEWER)),
    );

    let created = forge(Flavor::Forgejo)
        .create(
            &connection,
            &RepoRef::parse(REPO).unwrap(),
            &NewChangeRequest {
                head: "feature".to_owned(),
                base: "main".to_owned(),
                title: TITLE.to_owned(),
                body: BODY.to_owned(),
                draft: true,
            },
        )
        .unwrap();

    assert!(created.draft);
    assert_eq!(
        sent_to(&fake, Method::Post, &pulls),
        [json!({ "head": "feature", "base": "main", "title": DRAFT_TITLE, "body": BODY })]
    );
}

#[test]
fn a_pull_request_already_open_for_the_branches_is_a_conflict() {
    let (fake, connection) = setup(HOST);
    fake.method_reply(
        Method::Post,
        &format!("{}/pulls", repo_api(HOST)),
        CONFLICT,
        &json!({ "message": "pull request already exists for these targets" }),
    );

    let error = forge(Flavor::Gitea)
        .create(
            &connection,
            &RepoRef::parse(REPO).unwrap(),
            &NewChangeRequest {
                head: "feature".to_owned(),
                base: "main".to_owned(),
                title: TITLE.to_owned(),
                body: String::new(),
                draft: false,
            },
        )
        .unwrap_err();

    assert_eq!(error.reason(), Reason::Conflict);
}

#[test]
fn checking_out_fetches_the_pull_ref() {
    let (fake, connection) = setup(HOST);
    let mut pull = pull_request(TITLE, user(OTHER_ID, OTHER));
    pull["head"]["repo"]["full_name"] = json!("mona/hello");
    fake.json(&pull_api(HOST), &pull);

    let source = forge(Flavor::Forgejo)
        .checkout_source(&connection, &change())
        .unwrap();

    assert_eq!(source.fetch_ref, "refs/pull/7/head");
    assert_eq!(
        (source.head_ref.as_str(), source.head_sha.as_str()),
        ("feature", HEAD)
    );
    assert!(!source.same_repository);
}

#[test]
fn a_nested_repo_path_is_refused() {
    let (fake, connection) = setup(HOST);

    let error = forge(Flavor::Forgejo)
        .repository(&connection, &RepoRef::parse("group/sub/name").unwrap())
        .unwrap_err();

    assert_eq!(error.reason(), Reason::Invalid);
    assert!(fake.sent().is_empty());
}

fn issue(number: u64, title: &str) -> Value {
    json!({
        "number": number, "title": title, "html_url": format!("https://{HOST}/{REPO}/issues/{number}"),
        "state": "open", "user": user(OTHER_ID, OTHER), "assignee": null, "assignees": [user(VIEWER_ID, VIEWER)],
        "labels": [{ "name": "bug", "color": "ee0701", "description": "" }], "body": "Broken",
        "created_at": WHEN, "updated_at": WHEN, "repository": { "full_name": REPO }, "pull_request": null,
    })
}

#[test_case(Flavor::Forgejo, "", "type=issues&state=open&assigned=true&sort=recentupdate&limit=25&page=1"; "forgejo_assigned")]
#[test_case(Flavor::Gitea, "", "type=issues&state=open&assigned=true&limit=25&page=1"; "gitea_assigned")]
#[test_case(Flavor::Gitea, "crash", "type=issues&state=all&q=crash&limit=25&page=1"; "gitea_text")]
fn issues_are_searched_across_repositories(flavor: Flavor, query: &str, params: &str) {
    let (fake, connection) = setup(HOST);
    fake.json(
        &format!("{}/repos/issues/search?{params}", api(HOST)),
        &json!([issue(3, TITLE)]),
    );

    let page = forge(flavor)
        .search(&connection, None, query, None)
        .unwrap();

    assert_eq!(page.items[0].key, "octo/hello#3");
    assert_eq!(page.items[0].assignee.as_ref().unwrap().login, VIEWER);
}

#[test]
fn an_issue_key_is_looked_up_first() {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/issues/3", repo_api(HOST)), &issue(3, "Exact"));
    fake.json(
        &format!(
            "{}/repos/issues/search?type=issues&state=all&q=octo%2Fhello%233&sort=recentupdate&limit=25&page=1",
            api(HOST)
        ),
        &json!([issue(3, "Exact"), issue(4, "Other")]),
    );

    let page = forge(Flavor::Forgejo)
        .search(&connection, None, "octo/hello#3", None)
        .unwrap();

    let keys: Vec<_> = page.items.iter().map(|issue| issue.key.as_str()).collect();
    assert_eq!(keys, ["octo/hello#3", "octo/hello#4"]);
}

#[test]
fn an_issue_reads_its_comments() {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));
    fake.json(&format!("{}/issues/3", repo_api(HOST)), &issue(3, TITLE));
    fake.json(
        &format!("{}/issues/3/comments", repo_api(HOST)),
        &json!([{ "id": 50, "user": user(OTHER_ID, OTHER), "body": "Same here", "created_at": WHEN, "updated_at": WHEN, "html_url": "" }]),
    );

    let detail = forge(Flavor::Gitea)
        .issue(&connection, None, "octo/hello#3")
        .unwrap();

    assert_eq!(detail.body, "Broken");
    assert_eq!(detail.comments_list[0].body, "Same here");
    assert_eq!(detail.reporter.unwrap().login, OTHER);
}

#[test]
fn a_bare_issue_number_needs_its_repository() {
    let (fake, connection) = setup(HOST);

    let error = forge(Flavor::Gitea)
        .issue(&connection, None, "#3")
        .unwrap_err();

    assert_eq!(error, IntegrationError::Invalid(INVALID_KEY.to_owned()));
    assert!(fake.sent().is_empty());
}

#[test]
fn a_search_keeps_what_the_list_cannot_filter() {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));
    let mut merged = pull_request("Crash fix", user(VIEWER_ID, VIEWER));
    merged["state"] = json!("closed");
    merged["merged"] = json!(true);
    let mut closed = pull_request("Crash fix too", user(VIEWER_ID, VIEWER));
    closed["number"] = json!(8);
    closed["state"] = json!("closed");
    let mut other = pull_request("Unrelated", user(VIEWER_ID, VIEWER));
    other["number"] = json!(9);
    other["state"] = json!("closed");
    other["merged"] = json!(true);
    fake.json(
        &format!(
            "{}/pulls?state=closed&sort=recentupdate&poster=octo&limit=50&page=1",
            repo_api(HOST)
        ),
        &json!([merged, closed, other]),
    );

    let result = forge(Flavor::Forgejo)
        .search_change_requests(
            &connection,
            &serde_json::from_value::<SearchQuery>(json!({
                "repos": [REPO], "state": "merged", "involvement": "authored", "text": "crash",
            }))
            .unwrap(),
        )
        .unwrap();

    let found: Vec<_> = result
        .entries
        .iter()
        .map(|entry| (entry.change.number, entry.change.state, entry.mergeable))
        .collect();
    assert_eq!(found, [(NUMBER, ChangeRequestState::Merged, None)]);
    assert_eq!(result.cursor, None);
}

#[test]
fn a_search_for_reviews_keeps_those_asked_of_or_given_by_the_account() {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(3, "hubot"));
    let search = |involvement: &str| {
        format!(
            "{}/repos/issues/search?type=pulls&state=all&{involvement}=true&limit=50&page=1",
            api(HOST)
        )
    };
    fake.json(&search("review_requested"), &json!([]));
    fake.json(&search("reviewed"), &json!([issue(8, "Reviewed")]));
    let mut reviewed = pull_request("Reviewed", user(OTHER_ID, OTHER));
    reviewed["number"] = json!(8);
    reviewed["requested_reviewers"] = json!([]);
    let mut unrelated = pull_request("Unrelated", user(OTHER_ID, OTHER));
    unrelated["number"] = json!(9);
    unrelated["requested_reviewers"] = json!([]);
    fake.json(
        &format!(
            "{}/pulls?state=open&sort=recentupdate&limit=50&page=1",
            repo_api(HOST)
        ),
        &json!([
            pull_request(TITLE, user(OTHER_ID, OTHER)),
            reviewed,
            unrelated
        ]),
    );

    let result = forge(Flavor::Gitea)
        .search_change_requests(
            &connection,
            &SearchQuery {
                involvement: Involvement::Reviewing,
                state: SearchState::Open,
                ..serde_json::from_value(json!({ "repos": [REPO] })).unwrap()
            },
        )
        .unwrap();

    let found: Vec<_> = result
        .entries
        .iter()
        .map(|entry| (entry.change.number, entry.review_requested))
        .collect();
    assert_eq!(found, [(NUMBER, true), (8, false)]);
    assert_eq!(result.entries[0].mergeable, Some(Mergeable::Clean));
}

#[test]
fn stats_come_from_each_pull_request() {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull_request(TITLE, user(OTHER_ID, OTHER)));

    let stats = forge(Flavor::Forgejo)
        .stats(&connection, &[change()])
        .unwrap();

    assert_eq!(
        (
            stats[0].additions,
            stats[0].deletions,
            stats[0].changed_files
        ),
        (Some(3), Some(1), Some(2))
    );
}
