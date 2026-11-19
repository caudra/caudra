use std::sync::Arc;

use serde_json::{Value, json};
use test_case::test_case;
use url::Url;

use super::branches::{
    HEAD_MOVED as BRANCH_HEAD_MOVED, NO_RUN_APPROVALS, OTHER_REPOSITORY, PROTECTED_BRANCH,
    STILL_OPEN,
};
use super::collaboration::{NOT_A_LABEL, NOT_ON_PULL_REQUEST, NOT_OWN, REACTION_NOT_ALLOWED};
use super::discovery::{NOT_MEDIA, resolve};
use super::issues::INVALID_KEY;
use super::review::{
    CANNOT_MERGE, METHOD_REFUSED, NO_REPLIES, NO_RESOLVING, ONE_LINE_ONLY, RANGES_NEED_FORGEJO_16,
};
use super::version::{NOT_A_FORGE, Server, Version};
use super::{CODEBERG, FORGEJO, Flavor, Forge, GITEA};
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests,
};
use crate::connection::{Connection, RequestPolicy};
use crate::integration::{Descriptor, Integration};
use crate::issues::IssueTracker;
use crate::media::Media;
use crate::model::{
    AutoMergeChange, BranchUpdate, ChangeRequestEdit, ChangeRequestRef, ChangeRequestState,
    CheckConclusion, CheckStatus, ChecksSummary, DraftComment, FileStatus, Involvement,
    LabelChange, ListQuery, MergeMethod, MergeSubmission, Mergeable, NewChangeRequest,
    NewRepository, OwnerKind, Reaction, ReactionChange, ReferenceKind, ReferenceState, RepoRef,
    ReviewDecision, ReviewState, ReviewSubmission, ReviewVerdict, ReviewerChange, ReviewerOutcome,
    ReviewerTarget, SearchQuery, SearchState, Side, StateFilter, TargetState, UpdateMethod,
};
use crate::references::References;
use crate::repositories::Repositories;
use crate::testing::{Fake, TOKEN, connection};
use crate::transport::{Method, StreamResponse};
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
const CONTENT_TYPE: &str = "content-type";
const PNG: &[u8] = b"\x89PNG bytes";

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

    assert_eq!(checks.tested_sha.as_deref(), Some(HEAD));
    let checks = checks.items;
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

fn pull_comment(id: u64, author: Value, number: u64) -> Value {
    json!({
        "id": id, "user": author, "body": "Hi", "created_at": WHEN, "updated_at": WHEN,
        "html_url": format!("https://{HOST}/{REPO}/pulls/{number}#issuecomment-{id}"),
        "issue_url": "", "pull_request_url": format!("https://{HOST}/{REPO}/pulls/{number}"),
    })
}

/// A server at `host` whose viewer is `VIEWER` and whose comment 30 is on
/// pull request `on`, written by `author`.
fn comment_fixture(host: &str, author: Value, on: u64) -> (Arc<Fake>, Connection) {
    let (fake, connection) = setup(host);
    fake.json(&format!("{}/user", api(host)), &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{}/issues/comments/30", repo_api(host)),
        &pull_comment(30, author, on),
    );
    fake.json(
        &format!("{}/settings/ui", api(host)),
        &json!({ "allowed_reactions": ["+1", "-1", "heart"] }),
    );
    (fake, connection)
}

#[test_case(Flavor::Gitea, TITLE, json!({ "title": "New title", "body": BODY }); "gitea")]
#[test_case(Flavor::Forgejo, DRAFT_TITLE, json!({ "title": "WIP: New title", "body": BODY }); "forgejo_keeps_the_draft_prefix")]
fn an_edit_patches_the_pull_request(flavor: Flavor, title: &str, body: Value) {
    let (fake, connection) = setup(HOST);
    fake.json(
        &pull_api(HOST),
        &pull_request(title, user(VIEWER_ID, VIEWER)),
    );

    forge(flavor)
        .edit(
            &connection,
            &change(),
            &ChangeRequestEdit {
                title: Some("New title".to_owned()),
                body: Some(BODY.to_owned()),
            },
        )
        .unwrap();

    assert_eq!(sent_to(&fake, Method::Patch, &pull_api(HOST)), [body]);
}

#[test_case(Flavor::Gitea; "gitea")]
#[test_case(Flavor::Forgejo; "forgejo")]
fn an_own_comment_is_edited_and_deleted_through_the_comment_routes(flavor: Flavor) {
    let (fake, connection) = comment_fixture(HOST, user(VIEWER_ID, VIEWER), NUMBER);
    let url = format!("{}/issues/comments/30", repo_api(HOST));
    let mut edited = pull_comment(30, user(VIEWER_ID, VIEWER), NUMBER);
    edited["body"] = json!(BODY);
    fake.method_reply(Method::Patch, &url, OK, &edited);
    fake.method_reply(Method::Delete, &url, 204, &Value::Null);
    let integration = forge(flavor);

    let comment = integration
        .edit_comment(&connection, &change(), "30", BODY)
        .unwrap();
    integration
        .delete_comment(&connection, &change(), "30")
        .unwrap();

    assert_eq!((comment.body.as_str(), comment.can_edit), (BODY, true));
    assert_eq!(
        writes(&fake),
        [(Method::Patch, url.clone()), (Method::Delete, url.clone())]
    );
    assert_eq!(
        sent_to(&fake, Method::Patch, &url),
        [json!({ "body": BODY })]
    );
}

#[test_case(user(OTHER_ID, OTHER), NUMBER, IntegrationError::Forbidden(NOT_OWN.to_owned()); "another_authors")]
#[test_case(user(VIEWER_ID, VIEWER), 8, IntegrationError::NotFound(format!("30 {NOT_ON_PULL_REQUEST}")); "on_another_pull_request")]
fn a_comment_that_may_not_be_changed_sends_nothing(
    author: Value,
    on: u64,
    refusal: IntegrationError,
) {
    let (fake, connection) = comment_fixture(HOST, author, on);
    let integration = forge(Flavor::Forgejo);

    let edited = integration.edit_comment(&connection, &change(), "30", BODY);
    let deleted = integration.delete_comment(&connection, &change(), "30");

    assert_eq!(edited.unwrap_err(), refusal);
    assert_eq!(deleted.unwrap_err(), refusal);
    assert!(writes(&fake).is_empty());
}

#[test_case("react-description.example.test", None, Reaction::ThumbsUp, true, Method::Post, "issues/7/reactions", "+1"; "description")]
#[test_case("react-comment.example.test", Some("30"), Reaction::Heart, false, Method::Delete, "issues/comments/30/reactions", "heart"; "comment")]
fn a_reaction_names_the_servers_content(
    host: &str,
    subject: Option<&str>,
    reaction: Reaction,
    on: bool,
    method: Method,
    path: &str,
    content: &str,
) {
    let (fake, connection) = comment_fixture(host, user(OTHER_ID, OTHER), NUMBER);
    let url = format!("{}/{path}", repo_api(host));
    fake.method_reply(method, &url, OK, &Value::Null);

    forge(Flavor::Gitea)
        .react(
            &connection,
            &change(),
            &ReactionChange {
                subject: subject.map(str::to_owned),
                reaction,
                on,
            },
        )
        .unwrap();

    assert_eq!(
        sent_to(&fake, method, &url),
        [json!({ "content": content })]
    );
}

#[test]
fn a_reaction_the_server_does_not_allow_sends_nothing() {
    let host = "react-refused.example.test";
    let (fake, connection) = comment_fixture(host, user(OTHER_ID, OTHER), NUMBER);

    let refused = forge(Flavor::Forgejo).react(
        &connection,
        &change(),
        &ReactionChange {
            subject: None,
            reaction: Reaction::Rocket,
            on: true,
        },
    );

    assert_eq!(
        refused,
        Err(IntegrationError::Unsupported(
            REACTION_NOT_ALLOWED.to_owned()
        ))
    );
    assert!(writes(&fake).is_empty());
}

#[test]
fn the_detail_reads_reactions_and_a_scheduled_merge() {
    let host = "detail-reactions.example.test";
    let (fake, connection) = serving(host, NEWEST_GITEA);
    let mut pull = pull_request(TITLE, user(AUTHOR_ID, AUTHOR));
    pull["head"]["repo"]["full_name"] = json!("mona/hello");
    fake.json(&pull_api(host), &pull);
    fake.json(&format!("{}/user", api(host)), &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{}/issues/{NUMBER}/comments", repo_api(host)),
        &json!([pull_comment(30, user(OTHER_ID, OTHER), NUMBER)]),
    );
    fake.json(
        &format!("{}/reviews?limit=50&page=1", pull_api(host)),
        &json!([]),
    );
    fake.json(
        &format!("{}/issues/{NUMBER}/reactions?limit=50", repo_api(host)),
        &json!([
            { "user": user(VIEWER_ID, VIEWER), "content": "+1" },
            { "user": user(OTHER_ID, OTHER), "content": "+1" },
            { "user": user(OTHER_ID, OTHER), "content": "unicorn" },
        ]),
    );
    fake.reply(
        &format!("{}/issues/comments/30/reactions?limit=50", repo_api(host)),
        OK,
        &[],
        b"null".to_vec(),
    );
    fake.json(
        &format!(
            "{}/issues/{NUMBER}/timeline?limit=50&page=1",
            repo_api(host)
        ),
        &json!([
            { "type": "pull_scheduled_merge", "user": user(OTHER_ID, OTHER) },
            { "type": "pull_cancel_scheduled_merge", "user": user(OTHER_ID, OTHER) },
            { "type": "comment", "user": user(OTHER_ID, OTHER) },
            { "type": "pull_scheduled_merge", "user": user(VIEWER_ID, VIEWER) },
        ]),
    );

    let detail = forge(Flavor::Gitea).get(&connection, &change()).unwrap();

    let reactions: Vec<_> = detail
        .reactions
        .iter()
        .map(|group| (group.reaction, group.count, group.viewer_reacted))
        .collect();
    assert_eq!(reactions, [(Reaction::ThumbsUp, 2, true)]);
    assert!(detail.comments_list[0].reactions.is_empty());
    let auto_merge = detail.auto_merge.unwrap();
    assert_eq!(auto_merge.method, MergeMethod::Squash);
    assert_eq!(auto_merge.enabled_by.unwrap().login, VIEWER);
    assert!(detail.auto_merge_allowed && detail.viewer.can_approve_workflows);
}

#[test]
fn a_cancelled_scheduled_merge_is_not_armed() {
    let host = "detail-cancelled.example.test";
    let (fake, connection) = serving(host, FORGEJO_ANSWER);
    fake.json(
        &pull_api(host),
        &pull_request(TITLE, user(AUTHOR_ID, AUTHOR)),
    );
    fake.json(&format!("{}/user", api(host)), &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{}/issues/{NUMBER}/comments", repo_api(host)),
        &json!([]),
    );
    fake.json(
        &format!("{}/reviews?limit=50&page=1", pull_api(host)),
        &json!([]),
    );
    fake.json(
        &format!(
            "{}/issues/{NUMBER}/timeline?limit=50&page=1",
            repo_api(host)
        ),
        &json!([
            { "type": "pull_scheduled_merge", "user": user(VIEWER_ID, VIEWER) },
            { "type": "pull_cancel_scheduled_merge", "user": user(VIEWER_ID, VIEWER) },
        ]),
    );

    let detail = forge(Flavor::Forgejo).get(&connection, &change()).unwrap();

    assert_eq!(detail.auto_merge, None);
    assert!(!detail.viewer.can_approve_workflows);
}

#[test]
fn reviewer_candidates_put_those_asked_first_and_name_teams_by_organization() {
    let (fake, connection) = setup(HOST);
    let mut pull = pull_request(TITLE, user(AUTHOR_ID, AUTHOR));
    pull["requested_reviewers_teams"] =
        json!([{ "name": "core", "organization": { "name": "octo" } }]);
    fake.json(&pull_api(HOST), &pull);
    fake.json(
        &format!("{}/reviewers", repo_api(HOST)),
        &json!([
            user(AUTHOR_ID, AUTHOR),
            user(OTHER_ID, OTHER),
            user(3, "hubot")
        ]),
    );
    fake.json(
        &format!("{}/orgs/octo/teams?limit=50", api(HOST)),
        &json!([{ "name": "core", "organization": null }, { "name": "docs", "organization": null }]),
    );

    let candidates = forge(Flavor::Forgejo)
        .reviewer_candidates(&connection, &change(), "")
        .unwrap();
    let mona = forge(Flavor::Forgejo)
        .reviewer_candidates(&connection, &change(), "MON")
        .unwrap();

    let logins: Vec<(&str, bool)> = candidates
        .items
        .iter()
        .map(|participant| (participant.login.as_str(), participant.team))
        .collect();
    assert_eq!(
        logins,
        [
            ("hubot", false),
            (OTHER, false),
            ("octo/core", true),
            ("octo/docs", true)
        ]
    );
    assert_eq!(mona.items.len(), 1);
}

#[test]
fn a_person_owned_repository_offers_no_teams() {
    let (fake, connection) = setup(HOST);
    fake.json(
        &pull_api(HOST),
        &pull_request(TITLE, user(AUTHOR_ID, AUTHOR)),
    );
    fake.json(&format!("{}/reviewers", repo_api(HOST)), &json!([]));

    let candidates = forge(Flavor::Gitea)
        .reviewer_candidates(&connection, &change(), "")
        .unwrap();

    let logins: Vec<&str> = candidates
        .items
        .iter()
        .map(|participant| participant.login.as_str())
        .collect();
    assert_eq!(logins, ["hubot"]);
}

#[test]
fn reviewers_are_asked_and_dropped_by_login_and_team_name() {
    let (fake, connection) = setup(HOST);
    let url = format!("{}/requested_reviewers", pull_api(HOST));
    fake.method_reply(Method::Post, &url, 201, &json!([]));
    fake.method_reply(Method::Delete, &url, 204, &Value::Null);
    let target = |login: &str, team: bool| ReviewerTarget {
        login: login.to_owned(),
        team,
    };

    forge(Flavor::Gitea)
        .set_reviewers(
            &connection,
            &change(),
            &ReviewerChange {
                add: vec![target(OTHER, false), target("octo/core", true)],
                remove: vec![target("hubot", false)],
            },
        )
        .unwrap();

    assert_eq!(
        sent_to(&fake, Method::Post, &url),
        [json!({ "reviewers": [OTHER], "team_reviewers": ["core"] })]
    );
    assert_eq!(
        sent_to(&fake, Method::Delete, &url),
        [json!({ "reviewers": ["hubot"], "team_reviewers": [] })]
    );
}

fn labels_fixture(fake: &Fake) {
    fake.json(
        &format!("{}/labels?limit=50&page=1", repo_api(HOST)),
        &json!([{ "id": 11, "name": "bug", "color": "ee0701", "description": "" }]),
    );
    fake.json(
        &format!("{}/orgs/octo/labels?limit=50&page=1", api(HOST)),
        &json!([{ "id": 21, "name": "Triage", "color": "#00ff00", "description": "Look" }]),
    );
}

#[test]
fn labels_come_from_the_repository_and_its_organization() {
    let (fake, connection) = setup(HOST);
    labels_fixture(&fake);

    let labels = forge(Flavor::Forgejo)
        .label_candidates(&connection, &RepoRef::parse(REPO).unwrap())
        .unwrap();

    let names: Vec<(&str, Option<&str>)> = labels
        .items
        .iter()
        .map(|label| (label.name.as_str(), label.color.as_deref()))
        .collect();
    assert_eq!(names, [("bug", Some("ee0701")), ("Triage", Some("00ff00"))]);
    assert!(!labels.truncated);
}

#[test]
fn labels_are_set_by_id() {
    let (fake, connection) = setup(HOST);
    labels_fixture(&fake);
    let url = format!("{}/issues/{NUMBER}/labels", repo_api(HOST));
    fake.method_reply(Method::Post, &url, OK, &json!([]));
    fake.method_reply(Method::Delete, &format!("{url}/11"), 204, &Value::Null);

    forge(Flavor::Gitea)
        .set_labels(
            &connection,
            &change(),
            &LabelChange {
                add: vec!["triage".to_owned()],
                remove: vec!["bug".to_owned()],
            },
        )
        .unwrap();

    assert_eq!(
        writes(&fake),
        [
            (Method::Post, url.clone()),
            (Method::Delete, format!("{url}/11"))
        ]
    );
    assert_eq!(
        sent_to(&fake, Method::Post, &url),
        [json!({ "labels": [21] })]
    );
}

#[test]
fn an_unknown_label_sends_nothing() {
    let (fake, connection) = setup(HOST);
    labels_fixture(&fake);

    let refused = forge(Flavor::Gitea).set_labels(
        &connection,
        &change(),
        &LabelChange {
            add: vec!["bug".to_owned(), "nope".to_owned()],
            remove: Vec::new(),
        },
    );

    assert_eq!(
        refused,
        Err(IntegrationError::NotFound(format!("nope {NOT_A_LABEL}")))
    );
    assert!(writes(&fake).is_empty());
}

#[test_case(UpdateMethod::Merge, "merge"; "merge")]
#[test_case(UpdateMethod::Rebase, "rebase"; "rebase")]
fn updating_the_branch_names_its_style(method: UpdateMethod, style: &str) {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    let url = format!("{}/update?style={style}", pull_api(HOST));
    fake.method_reply(Method::Post, &url, OK, &Value::Null);

    forge(Flavor::Forgejo)
        .update_branch(
            &connection,
            &change(),
            &BranchUpdate {
                method,
                expected_head_sha: HEAD.to_owned(),
            },
        )
        .unwrap();

    assert_eq!(writes(&fake), [(Method::Post, url)]);
}

#[test]
fn a_branch_whose_head_moved_is_not_updated() {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull_request(TITLE, user(OTHER_ID, OTHER)));

    let refused = forge(Flavor::Gitea).update_branch(
        &connection,
        &change(),
        &BranchUpdate {
            method: UpdateMethod::Merge,
            expected_head_sha: OLD_HEAD.to_owned(),
        },
    );

    assert_eq!(
        refused,
        Err(IntegrationError::Conflict(BRANCH_HEAD_MOVED.to_owned()))
    );
    assert!(writes(&fake).is_empty());
}

fn closed_pull(head_ref: &str, head_repo: &str) -> Value {
    let mut pull = pull_request(TITLE, user(OTHER_ID, OTHER));
    pull["state"] = json!("closed");
    pull["merged"] = json!(true);
    pull["head"]["ref"] = json!(head_ref);
    pull["head"]["repo"]["full_name"] = json!(head_repo);
    pull
}

#[test_case(pull_request(TITLE, user(OTHER_ID, OTHER)), STILL_OPEN; "still_open")]
#[test_case(closed_pull("feature", "mona/hello"), OTHER_REPOSITORY; "from_a_fork")]
#[test_case(closed_pull("main", REPO), PROTECTED_BRANCH; "the_base")]
#[test_case(closed_pull("feature", REPO), BRANCH_HEAD_MOVED; "head_moved")]
fn a_branch_that_must_stay_is_not_deleted(pull: Value, refusal: &str) {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull);
    fake.json(
        &format!("{}/branches/feature", repo_api(HOST)),
        &json!({ "commit": { "id": "movedsha" } }),
    );

    let refused = forge(Flavor::Forgejo).delete_branch(&connection, &change(), HEAD);

    assert_eq!(refused, Err(IntegrationError::Conflict(refusal.to_owned())));
    assert!(writes(&fake).is_empty());
}

#[test]
fn a_default_branch_is_not_deleted() {
    let (fake, connection) = setup(HOST);
    let mut pull = closed_pull("trunk", REPO);
    pull["base"]["repo"]["default_branch"] = json!("trunk");
    pull["base"]["ref"] = json!("release");
    fake.json(&pull_api(HOST), &pull);

    let refused = forge(Flavor::Gitea).delete_branch(&connection, &change(), HEAD);

    assert_eq!(
        refused,
        Err(IntegrationError::Conflict(PROTECTED_BRANCH.to_owned()))
    );
    assert!(writes(&fake).is_empty());
}

#[test]
fn a_branch_at_the_expected_head_is_deleted() {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &closed_pull("fix/thing", REPO));
    let url = format!("{}/branches/fix/thing", repo_api(HOST));
    fake.method_reply(Method::Get, &url, OK, &json!({ "commit": { "id": HEAD } }));
    fake.method_reply(Method::Delete, &url, 204, &Value::Null);

    forge(Flavor::Gitea)
        .delete_branch(&connection, &change(), HEAD)
        .unwrap();

    assert_eq!(writes(&fake), [(Method::Delete, url)]);
}

#[test]
fn a_branch_already_gone_counts_as_deleted() {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &closed_pull("feature", REPO));

    forge(Flavor::Forgejo)
        .delete_branch(&connection, &change(), HEAD)
        .unwrap();

    assert!(writes(&fake).is_empty());
}

#[test_case(Flavor::Forgejo, "auto-forgejo.example.test", FORGEJO_ANSWER, json!({
    "Do": "squash", "head_commit_id": HEAD, "delete_branch_after_merge": false, "merge_when_checks_succeed": true,
}); "forgejo")]
#[test_case(Flavor::Gitea, "auto-gitea28.example.test", NEWEST_GITEA, json!({
    "do": "squash", "head_commit_id": HEAD, "delete_branch_after_merge": false, "merge_when_checks_succeed": true,
}); "newer_gitea")]
fn auto_merge_waits_for_the_checks(flavor: Flavor, host: &str, version: &str, body: Value) {
    let (fake, connection) = serving(host, version);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    let merge = format!("{}/merge", pull_api(host));
    fake.method_reply(Method::Post, &merge, 201, &Value::Null);

    forge(flavor)
        .set_auto_merge(
            &connection,
            &change(),
            &AutoMergeChange {
                method: Some(MergeMethod::Squash),
                expected_head_sha: HEAD.to_owned(),
            },
        )
        .unwrap();

    assert_eq!(sent_to(&fake, Method::Post, &merge), [body]);
}

#[test_case(204; "cancelled")]
#[test_case(404; "nothing_scheduled")]
fn disarming_cancels_the_scheduled_merge(status: u16) {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    let merge = format!("{}/merge", pull_api(HOST));
    fake.method_reply(Method::Delete, &merge, status, &Value::Null);

    forge(Flavor::Forgejo)
        .set_auto_merge(
            &connection,
            &change(),
            &AutoMergeChange {
                method: None,
                expected_head_sha: HEAD.to_owned(),
            },
        )
        .unwrap();

    assert_eq!(writes(&fake), [(Method::Delete, merge)]);
}

#[test]
fn neither_product_reverts() {
    let (fake, connection) = setup(HOST);

    let refused = forge(Flavor::Forgejo).revert(&connection, &change());

    assert_eq!(refused.unwrap_err().reason(), Reason::Unsupported);
    assert!(fake.sent().is_empty());
}

#[test]
fn forgejo_approves_no_workflow_runs() {
    let (fake, connection) = setup(HOST);

    let refused = forge(Flavor::Forgejo).approve_workflows(&connection, &change(), HEAD);

    assert_eq!(refused.unwrap_err().reason(), Reason::Unsupported);
    assert!(fake.sent().is_empty());
}

#[test]
fn an_older_gitea_approves_no_workflow_runs() {
    let (fake, connection) = serving("approve-gitea127.example.test", "1.27.0");

    let refused = forge(Flavor::Gitea).approve_workflows(&connection, &change(), HEAD);

    assert_eq!(
        refused,
        Err(IntegrationError::Unsupported(NO_RUN_APPROVALS.to_owned()))
    );
    assert!(writes(&fake).is_empty());
}

#[test]
fn gitea_approves_each_waiting_run_of_the_head() {
    let host = "approve-gitea28.example.test";
    let (fake, connection) = serving(host, NEWEST_GITEA);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    fake.json(
        &format!(
            "{}/actions/runs?head_sha={HEAD}&exclude_pull_requests=true",
            repo_api(host)
        ),
        &json!({ "workflow_runs": [
            { "id": 41, "head_sha": HEAD, "status": "waiting" },
            { "id": 42, "head_sha": HEAD, "status": "completed" },
            { "id": 43, "head_sha": OLD_HEAD, "status": "waiting" },
        ] }),
    );
    let approve = format!("{}/actions/runs/41/approve", repo_api(host));
    fake.method_reply(Method::Post, &approve, OK, &json!({}));

    forge(Flavor::Gitea)
        .approve_workflows(&connection, &change(), HEAD)
        .unwrap();

    assert_eq!(writes(&fake), [(Method::Post, approve)]);
}

#[test]
fn a_moved_head_approves_no_workflow_runs() {
    let host = "approve-moved.example.test";
    let (fake, connection) = serving(host, NEWEST_GITEA);
    fake.json(&pull_api(host), &pull_request(TITLE, user(OTHER_ID, OTHER)));

    let refused = forge(Flavor::Gitea).approve_workflows(&connection, &change(), OLD_HEAD);

    assert_eq!(
        refused,
        Err(IntegrationError::Conflict(BRANCH_HEAD_MOVED.to_owned()))
    );
    assert!(writes(&fake).is_empty());
}

#[test_case(Flavor::Forgejo, "issues?state=all&q=7&sort=recentupdate&limit=8&page=1"; "forgejo")]
#[test_case(Flavor::Gitea, "issues?state=all&q=7&limit=8&page=1"; "gitea")]
fn references_put_the_exact_number_first(flavor: Flavor, listing: &str) {
    let (fake, connection) = setup(HOST);
    let mut exact = issue(NUMBER, DRAFT_TITLE);
    exact["pull_request"] = json!({ "merged": false, "draft": false });
    fake.json(&format!("{}/issues/{NUMBER}", repo_api(HOST)), &exact);
    let mut merged = issue(17, "Bump 7");
    merged["pull_request"] = json!({ "merged": true });
    merged["state"] = json!("closed");
    fake.json(
        &format!("{}/{listing}", repo_api(HOST)),
        &json!([issue(27, "Seven"), merged, exact]),
    );

    let found = References::references(
        &forge(flavor),
        &connection,
        &RepoRef::parse(REPO).unwrap(),
        "#",
        "7",
    )
    .unwrap();

    let shapes: Vec<_> = found
        .iter()
        .map(|reference| {
            (
                reference.number,
                reference.kind,
                reference.state,
                reference.draft,
                reference.title.as_str(),
            )
        })
        .collect();
    assert_eq!(
        shapes,
        [
            (
                NUMBER,
                ReferenceKind::ChangeRequest,
                ReferenceState::Open,
                true,
                TITLE
            ),
            (
                27,
                ReferenceKind::Issue,
                ReferenceState::Open,
                false,
                "Seven"
            ),
            (
                17,
                ReferenceKind::ChangeRequest,
                ReferenceState::Merged,
                false,
                "Bump 7"
            ),
        ]
    );
}

#[test]
fn an_unknown_sigil_is_refused() {
    let (fake, connection) = setup(HOST);

    let refused = References::references(
        &forge(Flavor::Gitea),
        &connection,
        &RepoRef::parse(REPO).unwrap(),
        "!",
        "",
    );

    assert_eq!(refused.unwrap_err().reason(), Reason::Invalid);
    assert!(fake.sent().is_empty());
}

#[test]
fn mentions_come_from_the_assignees() {
    let (fake, connection) = setup(HOST);
    fake.json(
        &format!("{}/assignees", repo_api(HOST)),
        &json!([user(VIEWER_ID, VIEWER), user(OTHER_ID, OTHER)]),
    );

    let found = forge(Flavor::Forgejo)
        .mentions(&connection, &RepoRef::parse(REPO).unwrap(), "mo")
        .unwrap();

    let logins: Vec<&str> = found.iter().map(|person| person.login.as_str()).collect();
    assert_eq!(logins, [OTHER]);
}

fn repo_reply(full_name: &str, empty: bool) -> Value {
    json!({
        "full_name": full_name, "default_branch": "main", "empty": empty, "private": true,
        "description": "", "html_url": format!("https://{HOST}/{full_name}"),
        "clone_url": format!("https://{HOST}/{full_name}.git"), "ssh_url": "",
        "updated_at": WHEN,
    })
}

#[test_case("", "sort=updated&order=desc&limit=30&page=1&uid=1"; "own")]
#[test_case(" hello ", "sort=updated&order=desc&limit=30&page=1&q=hello"; "matching")]
fn repositories_are_searched(query: &str, params: &str) {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{}/repos/search?{params}", api(HOST)),
        &json!({ "ok": true, "data": [repo_reply(REPO, false), repo_reply("octo/new", true)] }),
    );

    let found = forge(Flavor::Gitea)
        .search_repositories(&connection, query, None)
        .unwrap();

    let shapes: Vec<_> = found
        .items
        .iter()
        .map(|repository| {
            (
                repository.path.as_str(),
                repository.default_branch.as_deref(),
                repository.clone_urls.ssh.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        shapes,
        [(REPO, Some("main"), None), ("octo/new", None, None)]
    );
    assert_eq!(found.next_cursor, None);
}

#[test]
fn owners_are_the_account_and_organizations_it_may_create_in() {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{}/user/orgs?limit=50&page=1", api(HOST)),
        &json!([
            { "name": "builders", "full_name": "Builders" },
            { "name": "readers", "full_name": "" },
            { "name": "unknown", "full_name": "" },
        ]),
    );
    fake.json(
        &format!("{}/users/{VIEWER}/orgs/builders/permissions", api(HOST)),
        &json!({ "can_create_repository": true }),
    );
    fake.json(
        &format!("{}/users/{VIEWER}/orgs/readers/permissions", api(HOST)),
        &json!({ "can_create_repository": false }),
    );

    let owners = forge(Flavor::Forgejo).owners(&connection).unwrap();

    let shapes: Vec<_> = owners
        .iter()
        .map(|owner| (owner.id.as_str(), owner.name.as_deref(), owner.kind))
        .collect();
    assert_eq!(
        shapes,
        [
            (VIEWER, Some("OCTO"), OwnerKind::User),
            ("builders", Some("Builders"), OwnerKind::Group),
            ("unknown", None, OwnerKind::Group),
        ]
    );
}

#[test_case(VIEWER, "user/repos"; "own")]
#[test_case("builders", "orgs/builders/repos"; "organization")]
fn a_repository_is_created_under_its_owner(owner: &str, path: &str) {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));
    let url = format!("{}/{path}", api(HOST));
    fake.method_reply(
        Method::Post,
        &url,
        201,
        &repo_reply(&format!("{owner}/hello"), true),
    );

    let created = forge(Flavor::Gitea)
        .create_repository(
            &connection,
            &NewRepository {
                owner: owner.to_owned(),
                name: "hello".to_owned(),
                private: true,
                description: None,
            },
        )
        .unwrap();

    assert_eq!(created.path.as_str(), format!("{owner}/hello"));
    assert_eq!(
        sent_to(&fake, Method::Post, &url),
        [json!({ "name": "hello", "private": true })]
    );
}

#[test]
fn a_taken_repository_name_is_a_conflict() {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));
    fake.method_reply(
        Method::Post,
        &format!("{}/user/repos", api(HOST)),
        CONFLICT,
        &json!({ "message": "The repository with the same name already exists." }),
    );

    let refused = forge(Flavor::Forgejo).create_repository(
        &connection,
        &NewRepository {
            owner: VIEWER.to_owned(),
            name: "hello".to_owned(),
            private: true,
            description: None,
        },
    );

    assert_eq!(refused.unwrap_err().reason(), Reason::Conflict);
}

const UUID: &str = "0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11";

#[test_case("https://forge.example.test/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", Some("https://forge.example.test/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11"); "attachment")]
#[test_case("https://forge.example.test/attachments/0B5C1E3A-7D2F-4C8E-9A61-3F0D2B7E5C11?x=1#y", Some("https://forge.example.test/attachments/0B5C1E3A-7D2F-4C8E-9A61-3F0D2B7E5C11"); "attachment_without_query")]
#[test_case("https://forge.example.test/octo/hello/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", Some("https://forge.example.test/octo/hello/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11"); "repository_attachment")]
#[test_case("https://forge.example.test/octo/hello/releases/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", Some("https://forge.example.test/octo/hello/releases/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11"); "release_attachment")]
#[test_case("https://forge.example.test/octo/hello/raw/branch/main/docs/shot.png", Some("https://forge.example.test/octo/hello/raw/branch/main/docs/shot.png"); "raw")]
#[test_case("https://forge.example.test/octo/hello/media/commit/abc123/clip.mp4", Some("https://forge.example.test/octo/hello/media/commit/abc123/clip.mp4"); "media")]
#[test_case("https://forge.example.test:8443/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", None; "another_port")]
#[test_case("https://evil.example/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", None; "foreign_host")]
#[test_case("https://forge.example.test.evil.example/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", None; "host_as_prefix")]
#[test_case("http://forge.example.test/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", None; "plain_http")]
#[test_case("https://me:pw@forge.example.test/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c11", None; "userinfo")]
#[test_case("https://forge.example.test/attachments/0b5c1e3a", None; "short_uuid")]
#[test_case("https://forge.example.test/attachments/0b5c1e3a-7d2f-4c8e-9a61-3f0d2b7e5c1g", None; "uuid_with_a_letter_past_f")]
#[test_case("https://forge.example.test/attachments/0b5c1e3a7d2f-4c8e-9a61-3f0d2b7e5c11-", None; "uuid_with_misplaced_hyphens")]
#[test_case("https://forge.example.test/octo/hello/raw/branch/main/x/%2E%2E%2f%2e%2e%2Fapi/v1/user", None; "encoded_dots")]
#[test_case("https://forge.example.test/octo/hello/raw/branch/main/a%2Fb.png", None; "encoded_slash")]
#[test_case("https://forge.example.test/octo/hello/raw/branch/main/a%5cb.png", None; "encoded_backslash")]
#[test_case("https://forge.example.test/octo/hello/raw/../../api/v1/user", None; "dots_resolved_away")]
#[test_case("https://forge.example.test/api/v1/raw/branch/main/x.png", None; "api_as_owner")]
#[test_case("https://forge.example.test/octo/hello/raw/main", None; "raw_without_a_file")]
#[test_case("https://forge.example.test/octo/hello/issues/3", None; "a_page")]
#[test_case("https://forge.example.test/octo/hello/src/branch/main/shot.png", None; "a_source_page")]
fn only_media_on_the_connections_host_resolves(url: &str, resolved: Option<&str>) {
    let found = resolve(HOST, &Url::parse(url).unwrap());

    assert_eq!(found.as_ref().map(|media| media.url.as_str()), resolved);
    assert!(found.is_none_or(|media| media.credentialed));
}

fn fetched_media(
    fake: &Arc<Fake>,
    connection: &Connection,
    url: &str,
) -> Result<StreamResponse, IntegrationError> {
    let integration = forge(Flavor::Forgejo);
    let repo = RepoRef::parse(REPO).unwrap();
    let media = integration
        .media_request(connection, &repo, &Url::parse(url).unwrap())
        .unwrap()
        .unwrap();
    let response = integration.fetch_media(connection, &repo, media, &[]);
    assert!(!fake.sent().is_empty());
    response
}

#[test]
fn an_attachment_is_fetched_with_the_token() {
    let (fake, connection) = setup(HOST);
    let attachment = format!("https://{HOST}/attachments/{UUID}");
    fake.reply(
        &attachment,
        OK,
        &[(CONTENT_TYPE, "image/png")],
        PNG.to_vec(),
    );

    let response = fetched_media(&fake, &connection, &attachment).unwrap();

    assert_eq!(response.status, OK);
    let sent = fake.sent();
    assert_eq!(sent[0].authorization, Some(format!("token {TOKEN}")));
    assert_eq!(sent[0].credential_header, AUTHORIZATION);
}

#[test]
fn a_sign_in_page_is_never_media_and_never_gets_the_token() {
    let (fake, connection) = setup(HOST);
    let attachment = format!("https://{HOST}/attachments/{UUID}");
    let login = format!("https://{HOST}/user/login");
    fake.reply(&attachment, 303, &[("location", "/user/login")], Vec::new());
    fake.reply(
        &login,
        OK,
        &[(CONTENT_TYPE, "text/html; charset=utf-8")],
        b"<html>".to_vec(),
    );

    let refused = fetched_media(&fake, &connection, &attachment);

    assert_eq!(
        refused.err(),
        Some(IntegrationError::NotFound(NOT_MEDIA.to_owned()))
    );
    let hops: Vec<(String, Option<String>)> = fake
        .sent()
        .into_iter()
        .map(|sent| (sent.url, sent.authorization))
        .collect();
    assert_eq!(
        hops,
        [(attachment, Some(format!("token {TOKEN}"))), (login, None)]
    );
}

#[test_case(Side::Old, Some("README.md?ref=mergebasesha"); "old_at_the_merge_base")]
#[test_case(Side::New, Some("README.md?ref=headsha"); "new_at_the_head")]
fn a_revision_is_read_through_the_media_route(side: Side, expected: Option<&str>) {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    fake.json(
        &format!("{}/files?limit=50&page=1", pull_api(HOST)),
        &json!([{ "filename": README, "status": "changed", "additions": 1, "deletions": 1 }]),
    );

    let media = forge(Flavor::Gitea)
        .revision_media(&connection, &change(), README, side)
        .unwrap();

    assert_eq!(
        media.map(|media| (media.url.to_string(), media.credentialed)),
        expected.map(|rest| (format!("{}/media/{rest}", repo_api(HOST)), true))
    );
}

#[test]
fn an_added_file_has_no_old_revision() {
    let (fake, connection) = setup(HOST);
    fake.json(&pull_api(HOST), &pull_request(TITLE, user(OTHER_ID, OTHER)));
    fake.json(
        &format!("{}/files?limit=50&page=1", pull_api(HOST)),
        &json!([{ "filename": "logo.png", "status": "added", "additions": 0, "deletions": 0 }]),
    );

    let media = forge(Flavor::Forgejo)
        .revision_media(&connection, &change(), "logo.png", Side::Old)
        .unwrap();

    assert_eq!(media, None);
}

#[test_case(VIEWER_ID, None; "own")]
#[test_case(OTHER_ID, Some(IntegrationError::Forbidden(NOT_OWN.to_owned())); "another_authors")]
fn a_review_comment_is_found_among_the_reviews(author: i64, refusal: Option<IntegrationError>) {
    let (fake, connection) = setup(HOST);
    fake.json(&format!("{}/user", api(HOST)), &user(VIEWER_ID, VIEWER));
    let url = format!("{}/issues/comments/12", repo_api(HOST));
    fake.reply(&url, 204, &[], Vec::new());
    fake.json(
        &format!("{}/reviews?limit=50&page=1", pull_api(HOST)),
        &json!([review(5, "COMMENT", HEAD, 0), review(6, "COMMENT", HEAD, 2)]),
    );
    let mut comment = review_comment(12, 3, 0, 0);
    comment["user"] = user(author, VIEWER);
    fake.json(
        &format!("{}/reviews/6/comments", pull_api(HOST)),
        &json!([review_comment(11, 2, 0, 0), comment]),
    );
    fake.method_reply(
        Method::Patch,
        &url,
        OK,
        &pull_comment(12, user(author, VIEWER), NUMBER),
    );

    let edited = forge(Flavor::Gitea).edit_comment(&connection, &change(), "12", BODY);

    match refusal {
        None => {
            assert_eq!(edited.unwrap().id, "12");
            assert_eq!(writes(&fake), [(Method::Patch, url)]);
        }
        Some(refusal) => {
            assert_eq!(edited.unwrap_err(), refusal);
            assert!(writes(&fake).is_empty());
        }
    }
}
