#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use test_case::test_case;
use url::Url;

use super::branches::{HEAD_MOVED, ONLY_REBASE, STILL_OPEN};
use super::collaboration::{NO_TEAMS, NOT_OWN};
use super::discovery::UNKNOWN_SIGIL;
use super::merge_requests::{MAX_SIDE_BYTES, outdated, version_at_least};
use super::review::{METHOD_REFUSED, NO_REQUEST_CHANGES};
use super::wire::{DiffRefs, Position, drafted, reaction_name, reaction_of, undrafted};
use super::{GitLab, OAUTH_FIELD, cli};
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests,
};
use crate::connection::{Connection, Credential, Host, Secret};
use crate::integration::Integration;
use crate::issues::IssueTracker;
use crate::media::Media;
use crate::model::{
    AutoMergeChange, BranchUpdate, ChangeRequestEdit, ChangeRequestRef, CheckConclusion,
    CheckStatus, DraftComment, FileStatus, LabelChange, ListQuery, MergeMethod, MergeSubmission,
    Mergeable, NewChangeRequest, NewRepository, OwnerKind, Reaction, ReactionChange,
    ReferenceState, RepoRef, ReviewState, ReviewSubmission, ReviewVerdict, ReviewerChange,
    ReviewerTarget, SearchQuery, Side, TargetState, UpdateMethod,
};
use crate::references::References;
use crate::repositories::Repositories;
use crate::testing::{CONNECTION_ID, Fake, TOKEN, TOKEN_FIELD, connection, fresh_for, http};
use crate::transport::Method;
use crate::{IntegrationError, Reason};

const HOST: &str = "gitlab.example.test";
const USER: &str = "https://gitlab.example.test/api/v4/user";
const PROJECT: &str = "https://gitlab.example.test/api/v4/projects/octo%2Fhello";
const MR: &str = "https://gitlab.example.test/api/v4/projects/octo%2Fhello/merge_requests/7";
const MR_DETAIL: &str = "https://gitlab.example.test/api/v4/projects/octo%2Fhello/merge_requests/7?include_diverged_commits_count=true&with_labels_details=true";
const MR_NOTES: &str =
    "https://gitlab.example.test/api/v4/projects/octo%2Fhello/merge_requests/7/notes";
const MR_DISCUSSIONS: &str =
    "https://gitlab.example.test/api/v4/projects/octo%2Fhello/merge_requests/7/discussions";
const DIFFS: &str = "https://gitlab.example.test/api/v4/projects/octo%2Fhello/merge_requests/7/diffs?per_page=30&page=1";
const CHANGES: &str = "https://gitlab.example.test/api/v4/projects/octo%2Fhello/merge_requests/7/changes?access_raw_diffs=true";
const GRAPHQL: &str = "https://gitlab.example.test/api/graphql";
const CHECKS: &str = "MergeRequestChecks";
const REPO: &str = "octo/hello";
const NUMBER: u64 = 7;
const HEAD: &str = "headsha";
const BASE: &str = "basesha";
const START: &str = "startsha";
const VIEWER_ID: u64 = 1;
const VIEWER: &str = "octo";
const OTHER_ID: u64 = 2;
const OTHER: &str = "mona";
const WHEN: &str = "2026-01-02T03:04:05Z";
const PATH: &str = "src/lib.rs";
const DIFF: &str = "@@ -1,2 +1,2 @@\n-fn old() {}\n+fn new() {}\n keep\n";
const PRIVATE_TOKEN: &str = "private-token";
const AUTHORIZATION: &str = "authorization";
const BEARER_TOKEN: &str = "Bearer ghp_canary4711";
const TITLE: &str = "Fix the thing";
const DRAFT_TITLE: &str = "Draft: Fix the thing";
const OAUTH_SET: &str = "true";
#[cfg(unix)]
const GLAB_TOKEN: &str = "glpat-fromglab";
#[cfg(unix)]
const STATUS_MARK: &str = "status-checked";
const OK: u16 = 200;
const OLD_LINE: &str = "fn old() {}\n";
const NEW_LINE: &str = "fn new() {}\n";
const PATH_SEGMENT: &str = "src%2Flib.rs";
const RENAMED_FROM: &str = "src/old.rs";
const RENAMED_SEGMENT: &str = "src%2Fold.rs";
const NEW_FILE: &str = "new_file";
const DELETED_FILE: &str = "deleted_file";
const RENAMED_FILE: &str = "renamed_file";
const SIZE_HEADER: &str = "x-gitlab-size";
const OLD_SIZE: u64 = 2048;
const NEW_SIZE: u64 = 4096;
const RANGE: &str = "range";
const FIRST_BYTES: &str = "bytes=0-99";

fn raw(segment: &str, sha: &str) -> String {
    format!("{PROJECT}/repository/files/{segment}/raw?ref={sha}")
}

fn metadata(segment: &str, sha: &str) -> String {
    format!("{PROJECT}/repository/files/{segment}?ref={sha}")
}

fn change() -> ChangeRequestRef {
    ChangeRequestRef {
        repo: RepoRef::parse(REPO).unwrap(),
        number: NUMBER,
    }
}

fn repo() -> RepoRef {
    RepoRef::parse(REPO).unwrap()
}

fn setup() -> (Arc<Fake>, Connection) {
    let fake = Arc::new(Fake::default());
    let connection = connection(&fake, HOST);
    (fake, connection)
}

fn user(id: u64, username: &str) -> Value {
    json!({ "id": id, "username": username, "name": username.to_uppercase(), "web_url": format!("https://{HOST}/{username}") })
}

fn merge_request(state: &str, title: &str) -> Value {
    json!({
        "iid": NUMBER, "title": title, "web_url": format!("https://{HOST}/{REPO}/-/merge_requests/{NUMBER}"),
        "state": state, "draft": title.starts_with("Draft"), "author": user(OTHER_ID, OTHER),
        "source_branch": "feature", "target_branch": "main", "sha": HEAD,
        "created_at": WHEN, "updated_at": WHEN, "source_project_id": 1, "target_project_id": 1,
        "reviewers": [user(OTHER_ID + 1, "hubot")], "user": { "can_merge": true },
        "diff_refs": { "base_sha": BASE, "start_sha": START, "head_sha": HEAD },
        "head_pipeline": { "status": "failed", "web_url": "https://gitlab.example.test/p/1" },
        "labels": [{ "name": "bug", "color": "#d9534f", "description": null }],
    })
}

fn project(access: u32) -> Value {
    json!({
        "path_with_namespace": REPO, "default_branch": "main", "web_url": format!("https://{HOST}/{REPO}"),
        "http_url_to_repo": format!("https://{HOST}/{REPO}.git"), "ssh_url_to_repo": format!("git@{HOST}:{REPO}.git"),
        "visibility": "private", "merge_method": "merge", "squash_option": "default_off",
        "permissions": { "project_access": { "access_level": access }, "group_access": null },
    })
}

fn note(id: u64, author: u64, system: bool) -> Value {
    json!({
        "id": id, "body": format!("note {id}"), "author": user(author, if author == VIEWER_ID { VIEWER } else { OTHER }),
        "created_at": WHEN, "updated_at": WHEN, "system": system,
    })
}

fn diff_file() -> Value {
    json!({ "old_path": PATH, "new_path": PATH, "diff": DIFF, "b_mode": "100644" })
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
        .filter(|sent| sent.method != Method::Get && sent.operation.is_none())
        .map(|sent| (sent.method, sent.url))
        .collect()
}

#[test]
fn a_pasted_token_goes_in_the_private_token_header() {
    let (fake, connection) = setup();
    fake.json(USER, &user(VIEWER_ID, VIEWER));

    let account = GitLab.probe(&connection).unwrap();

    let sent = &fake.sent()[0];
    assert_eq!(account.login, VIEWER);
    assert_eq!(sent.url, USER);
    assert_eq!(sent.credential_header, PRIVATE_TOKEN);
    assert_eq!(sent.authorization.as_deref(), Some(TOKEN));
}

#[test]
fn an_oauth_token_goes_as_a_bearer_token() {
    let fake = Arc::new(Fake::default());
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    let connection = Connection::new(
        CONNECTION_ID.to_owned(),
        Host::parse(HOST).unwrap(),
        Credential::new(
            [
                (TOKEN_FIELD.to_owned(), Secret::new(TOKEN.to_owned())),
                (OAUTH_FIELD.to_owned(), Secret::new(OAUTH_SET.to_owned())),
            ]
            .into(),
        ),
        http(&fake),
        fresh_for(Duration::ZERO),
    );

    GitLab.probe(&connection).unwrap();

    let sent = &fake.sent()[0];
    assert_eq!(sent.credential_header, AUTHORIZATION);
    assert_eq!(sent.authorization.as_deref(), Some(BEARER_TOKEN));
}

#[test]
fn a_self_managed_host_with_a_port_is_its_own_api_root() {
    let fake = Arc::new(Fake::default());
    let connection = connection(&fake, "gitlab.example.test:8443");
    fake.json(
        "https://gitlab.example.test:8443/api/v4/user",
        &user(VIEWER_ID, VIEWER),
    );

    assert_eq!(GitLab.probe(&connection).unwrap().login, VIEWER);
}

#[cfg(unix)]
fn fake_glab(dir: &Path, oauth: &str, token: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("glab");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             [ \"$GLAB_NO_PROMPT\" = true ] || exit 3\n\
             case \"$*\" in\n\
             \"config get is_oauth2 --host {HOST}\") echo '{oauth}' ;;\n\
             \"config get token --host {HOST}\") echo '{token}' ;;\n\
             \"auth status --hostname {HOST}\") touch '{}' ;;\n\
             *) exit 1 ;;\n\
             esac\n",
            dir.join(STATUS_MARK).display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
#[test_case("", false; "pasted_style_token")]
#[test_case(OAUTH_SET, true; "oauth_token")]
fn the_glab_login_gives_its_token(oauth: &str, bearer: bool) {
    let dir = tempfile::tempdir().unwrap();
    let glab = fake_glab(dir.path(), oauth, GLAB_TOKEN);

    let credential = cli::glab_credential(glab.as_os_str(), &Host::parse(HOST).unwrap()).unwrap();

    assert_eq!(credential.field(TOKEN_FIELD).unwrap().expose(), GLAB_TOKEN);
    assert_eq!(credential.field(OAUTH_FIELD).is_some(), bearer);
    assert_eq!(dir.path().join(STATUS_MARK).exists(), bearer);
}

#[cfg(unix)]
#[test]
fn a_glab_without_a_login_is_unauthorized() {
    let dir = tempfile::tempdir().unwrap();
    let glab = fake_glab(dir.path(), "", "");

    let error = cli::glab_credential(glab.as_os_str(), &Host::parse(HOST).unwrap()).unwrap_err();

    assert_eq!(error.reason(), Reason::Unauthorized);
}

#[test]
fn a_missing_glab_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();

    let error = cli::glab_credential(
        dir.path().join("glab").as_os_str(),
        &Host::parse(HOST).unwrap(),
    )
    .unwrap_err();

    assert_eq!(error.reason(), Reason::Unsupported);
}

#[test_case("18.9.0-ee", true; "first_with_it")]
#[test_case("18.10.1", true; "later_minor")]
#[test_case("19.0.0-pre", true; "later_major")]
#[test_case("18.8.4", false; "older")]
#[test_case("garbage", false; "unreadable")]
fn requesting_changes_needs_a_new_enough_gitlab(version: &str, supported: bool) {
    assert_eq!(version_at_least(version, (18, 9)), supported);
}

#[test_case("old.gitlab.example.test", "18.8.0", Some(vec![ReviewVerdict::Approve, ReviewVerdict::Comment]); "older_offers_two")]
#[test_case("new.gitlab.example.test", "18.9.0", None; "newer_offers_all")]
fn the_detail_says_which_verdicts_the_gitlab_takes(
    host: &str,
    version: &str,
    verdicts: Option<Vec<ReviewVerdict>>,
) {
    let fake = Arc::new(Fake::default());
    let connection = connection(&fake, host);
    let api = format!("https://{host}/api/v4");
    let mr = format!("{api}/projects/octo%2Fhello/merge_requests/7");
    fake.json(
        &format!("{mr}?include_diverged_commits_count=true&with_labels_details=true"),
        &merge_request("opened", TITLE),
    );
    fake.json(&format!("{api}/projects/octo%2Fhello"), &project(30));
    fake.json(&format!("{api}/user"), &user(VIEWER_ID, VIEWER));
    fake.json(&format!("{api}/version"), &json!({ "version": version }));
    fake.json(
        &format!("{mr}/notes?sort=asc&order_by=created_at&per_page=100&page=1"),
        &json!([]),
    );
    fake.json(&format!("{mr}/award_emoji?per_page=100&page=1"), &json!([]));

    let detail = GitLab.get(&connection, &change()).unwrap();

    assert_eq!(detail.verdicts, verdicts);
}

#[test]
fn asking_for_changes_on_an_older_gitlab_sends_nothing() {
    let fake = Arc::new(Fake::default());
    let host = "older.gitlab.example.test";
    let connection = connection(&fake, host);
    fake.json(
        &format!("https://{host}/api/v4/version"),
        &json!({ "version": "17.11.0" }),
    );

    let error = GitLab
        .submit_review(
            &connection,
            &change(),
            &ReviewSubmission {
                verdict: ReviewVerdict::RequestChanges,
                body: TITLE.to_owned(),
                comments: Vec::new(),
            },
        )
        .unwrap_err();

    assert_eq!(error.to_string(), NO_REQUEST_CHANGES);
    assert!(writes(&fake).is_empty());
}

#[test]
fn asking_for_changes_publishes_the_review_with_that_state() {
    let fake = Arc::new(Fake::default());
    let host = "newer.gitlab.example.test";
    let connection = connection(&fake, host);
    let api = format!("https://{host}/api/v4");
    fake.json(&format!("{api}/version"), &json!({ "version": "18.9.1" }));
    fake.json(&format!("{api}/user"), &user(VIEWER_ID, VIEWER));
    let publish = format!("{api}/projects/octo%2Fhello/merge_requests/7/draft_notes/bulk_publish");
    fake.reply(&publish, 204, &[], Vec::new());

    let review = GitLab
        .submit_review(
            &connection,
            &change(),
            &ReviewSubmission {
                verdict: ReviewVerdict::RequestChanges,
                body: TITLE.to_owned(),
                comments: Vec::new(),
            },
        )
        .unwrap();

    assert_eq!(review.state, ReviewState::ChangesRequested);
    assert_eq!(
        sent_to(&fake, Method::Post, &publish),
        [json!({ "note": TITLE, "reviewer_state": "requested_changes" })]
    );
}

#[test]
fn a_review_sends_line_comments_then_the_body_then_the_approval() {
    let (fake, connection) = setup();
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([diff_file()]));
    fake.method_reply(
        Method::Post,
        MR_DISCUSSIONS,
        201,
        &json!({ "id": "d1", "notes": [] }),
    );
    fake.method_reply(Method::Post, MR_NOTES, 201, &note(9, VIEWER_ID, false));
    fake.method_reply(Method::Post, &format!("{MR}/approve"), 201, &json!({}));

    let review = GitLab
        .submit_review(
            &connection,
            &change(),
            &ReviewSubmission {
                verdict: ReviewVerdict::Approve,
                body: TITLE.to_owned(),
                comments: vec![DraftComment {
                    path: PATH.to_owned(),
                    line: 1,
                    side: Side::New,
                    start_line: None,
                    body: "Nice".to_owned(),
                }],
            },
        )
        .unwrap();

    assert_eq!(review.state, ReviewState::Approved);
    assert_eq!(
        writes(&fake),
        [
            (Method::Post, MR_DISCUSSIONS.to_owned()),
            (Method::Post, MR_NOTES.to_owned()),
            (Method::Post, format!("{MR}/approve")),
        ]
    );
    assert_eq!(
        sent_to(&fake, Method::Post, MR_DISCUSSIONS)[0],
        json!({
            "body": "Nice",
            "position": {
                "position_type": "text", "base_sha": BASE, "start_sha": START, "head_sha": HEAD,
                "old_path": PATH, "new_path": PATH, "new_line": 1,
            },
        })
    );
}

#[test_case(Side::New, 2, (Some(2), Some(2)); "unchanged_line_has_both")]
#[test_case(Side::New, 1, (None, Some(1)); "added_line_has_new_only")]
#[test_case(Side::Old, 1, (Some(1), None); "removed_line_has_old_only")]
#[test_case(Side::New, 10, (Some(10), Some(10)); "after_the_hunk")]
fn a_line_comment_names_the_lines_gitlab_expects(
    side: Side,
    line: u64,
    expected: (Option<u64>, Option<u64>),
) {
    assert_eq!(
        super::merge_requests::line_pair(
            "@@ -1,2 +1,2 @@\n-fn old() {}\n+fn new() {}\n keep\n",
            side,
            line
        ),
        expected
    );
}

#[test_case(TITLE, TargetState::Draft, Some(DRAFT_TITLE); "to_draft")]
#[test_case(DRAFT_TITLE, TargetState::Ready, Some(TITLE); "to_ready")]
#[test_case(DRAFT_TITLE, TargetState::Draft, None; "already_draft")]
#[test_case(TITLE, TargetState::Ready, None; "already_ready")]
fn draft_toggles_the_title_prefix(current: &str, target: TargetState, sent: Option<&str>) {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", current));
    fake.method_reply(Method::Put, MR, 200, &merge_request("opened", TITLE));

    GitLab.set_state(&connection, &change(), target).unwrap();

    let bodies = sent_to(&fake, Method::Put, MR);
    assert_eq!(
        bodies,
        sent.map(|title| json!({ "title": title }))
            .into_iter()
            .collect::<Vec<_>>()
    );
}

#[test_case("[Draft] Fix", "Fix"; "brackets")]
#[test_case("(draft) Fix", "Fix"; "parentheses")]
#[test_case("Draft: Draft: Fix", "Fix"; "repeated")]
#[test_case("Drafting Fix", "Drafting Fix"; "word_that_starts_alike")]
fn every_draft_marker_comes_off(title: &str, plain: &str) {
    assert_eq!(undrafted(title), plain);
    assert_eq!(drafted(title), format!("Draft: {plain}"));
}

#[test_case(TargetState::Closed, "close"; "close")]
#[test_case(TargetState::Open, "reopen"; "reopen")]
fn closing_and_reopening_send_a_state_event(target: TargetState, event: &str) {
    let (fake, connection) = setup();
    fake.method_reply(Method::Put, MR, 200, &merge_request("closed", TITLE));

    GitLab.set_state(&connection, &change(), target).unwrap();

    assert_eq!(
        sent_to(&fake, Method::Put, MR),
        [json!({ "state_event": event })]
    );
}

fn position(base: &str, start: &str, head: &str) -> Position {
    serde_json::from_value(json!({ "base_sha": base, "start_sha": start, "head_sha": head }))
        .unwrap()
}

#[test_case(BASE, START, HEAD, false; "current")]
#[test_case(BASE, START, "oldhead", true; "head_moved")]
#[test_case("oldbase", START, HEAD, true; "base_moved")]
fn a_thread_is_outdated_when_its_diff_is_not_the_current_one(
    base: &str,
    start: &str,
    head: &str,
    stale: bool,
) {
    let refs = DiffRefs {
        base_sha: BASE.to_owned(),
        start_sha: START.to_owned(),
        head_sha: HEAD.to_owned(),
    };

    assert_eq!(outdated(&position(base, start, head), Some(&refs)), stale);
}

#[test_case(Reaction::ThumbsUp, "thumbsup")]
#[test_case(Reaction::ThumbsDown, "thumbsdown")]
#[test_case(Reaction::Laugh, "laughing")]
#[test_case(Reaction::Hooray, "tada")]
#[test_case(Reaction::Confused, "confused")]
#[test_case(Reaction::Heart, "heart")]
#[test_case(Reaction::Rocket, "rocket")]
#[test_case(Reaction::Eyes, "eyes")]
fn each_reaction_is_one_award_emoji(reaction: Reaction, name: &str) {
    assert_eq!(reaction_name(reaction), name);
    assert_eq!(reaction_of(name), Some(reaction));
}

#[test]
fn an_emoji_without_a_reaction_is_left_out() {
    assert_eq!(reaction_of("blowfish"), None);
}

#[test]
fn the_list_pages_by_number_and_stops_on_a_short_page() {
    let (fake, connection) = setup();
    let url = format!(
        "{PROJECT}/merge_requests?state=opened&order_by=updated_at&sort=desc&with_labels_details=true&per_page=30&page=1&source_branch=feature"
    );
    fake.json(&url, &json!([merge_request("opened", DRAFT_TITLE)]));

    let page = GitLab
        .list(
            &connection,
            &repo(),
            &ListQuery {
                branch: Some("feature".to_owned()),
                ..ListQuery::default()
            },
        )
        .unwrap();

    let first = &page.items[0];
    assert_eq!(page.next_cursor, None);
    assert_eq!((first.title.as_str(), first.draft), (TITLE, true));
    assert_eq!(first.labels[0].color.as_deref(), Some("d9534f"));
}

#[test]
fn the_detail_reads_permissions_merge_methods_and_reactions() {
    let (fake, connection) = setup();
    fake.json(MR_DETAIL, &merge_request("opened", TITLE));
    fake.json(PROJECT, &project(30));
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{MR_NOTES}?sort=asc&order_by=created_at&per_page=100&page=1"),
        &json!([note(1, VIEWER_ID, false), note(2, OTHER_ID, true)]),
    );
    fake.json(
        &format!("{MR}/award_emoji?per_page=100&page=1"),
        &json!([{ "id": 5, "name": "thumbsup", "user": user(VIEWER_ID, VIEWER) }]),
    );

    let detail = GitLab.get(&connection, &change()).unwrap();

    assert_eq!(detail.comments_list.len(), 1);
    assert!(detail.comments_list[0].can_edit);
    assert_eq!(
        detail.merge_methods,
        Some(vec![MergeMethod::Merge, MergeMethod::Squash])
    );
    assert!(detail.viewer.can_merge && detail.viewer.can_update_branch);
    assert!(!detail.viewer.is_author);
    assert!(detail.reactions[0].viewer_reacted);
}

#[test]
fn checks_are_jobs_by_stage_without_retried_ones() {
    let (fake, connection) = setup();
    fake.operation(
        GRAPHQL,
        CHECKS,
        &json!({ "data": { "project": { "mergeRequest": { "headPipeline": { "sha": HEAD, "stages": { "nodes": [
            { "name": "test", "jobs": { "nodes": [
                { "name": "unit", "status": "SUCCESS", "allowFailure": false, "retried": false, "webPath": "/octo/hello/-/jobs/1" },
                { "name": "unit", "status": "FAILED", "allowFailure": false, "retried": true },
                { "name": "lint", "status": "FAILED", "allowFailure": true, "retried": false },
            ] } },
        ] } } } } } }),
    );

    let checks = GitLab.checks(&connection, &change()).unwrap();

    assert_eq!(checks.tested_sha.as_deref(), Some(HEAD));
    let checks = checks.items;
    let names: Vec<_> = checks
        .iter()
        .map(|check| (check.name.as_str(), check.conclusion))
        .collect();
    assert_eq!(
        names,
        [
            ("test / unit", Some(CheckConclusion::Success)),
            ("test / lint", Some(CheckConclusion::Neutral)),
        ]
    );
    assert_eq!(
        checks[0].url.as_deref(),
        Some("https://gitlab.example.test/octo/hello/-/jobs/1")
    );
}

#[test]
fn checks_fall_back_to_the_pipeline_when_the_query_fails() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));

    let checks = GitLab.checks(&connection, &change()).unwrap();

    let checks = checks.items;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].name, "Pipeline");
    assert_eq!(
        (checks[0].status, checks[0].conclusion),
        (CheckStatus::Completed, Some(CheckConclusion::Failure))
    );
}

fn revision_of(diff: &str) -> Option<String> {
    let (fake, connection) = setup();
    let mut file = diff_file();
    file["diff"] = json!(diff);
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([file]));
    GitLab.files(&connection, &change()).unwrap().items[0]
        .revision
        .clone()
}

#[test]
fn files_count_their_lines() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([diff_file()]));

    let file = &GitLab.files(&connection, &change()).unwrap().items[0];

    assert_eq!((file.additions, file.deletions), (1, 1));
    assert_eq!(file.status, FileStatus::Modified);
}

#[test]
fn a_file_revision_follows_its_diff() {
    let revision = revision_of(DIFF);

    assert_eq!(revision.as_ref().map(String::len), Some(16));
    assert_eq!(revision, revision_of(DIFF));
    assert_ne!(revision, revision_of("@@ -1 +1 @@\n-a\n+b\n"));
}

#[test]
fn files_fall_back_to_the_older_endpoint() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(
        CHANGES,
        &json!({ "changes": [{ "old_path": "a", "new_path": "b", "renamed_file": true, "diff": "" }] }),
    );

    let files = GitLab.files(&connection, &change()).unwrap();

    assert_eq!(files.items[0].status, FileStatus::Renamed);
    assert_eq!(files.items[0].previous_path.as_deref(), Some("a"));
    assert!(!files.items[0].binary);
}

#[test]
fn file_revisions_read_both_sides_at_the_diff_commits() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([diff_file()]));
    fake.reply(&raw(PATH_SEGMENT, BASE), OK, &[], OLD_LINE.into());
    fake.reply(&raw(PATH_SEGMENT, HEAD), OK, &[], NEW_LINE.into());

    let revisions = GitLab.file_revisions(&connection, &change(), PATH).unwrap();

    assert_eq!(revisions.old.as_deref(), Some(OLD_LINE));
    assert_eq!(revisions.new.as_deref(), Some(NEW_LINE));
    assert_eq!(
        (revisions.old_size, revisions.new_size),
        (Some(OLD_LINE.len() as u64), Some(NEW_LINE.len() as u64))
    );
    assert!(fake.sent().iter().all(|sent| sent.method != Method::Head));
}

fn changed(flag: Option<&str>, old_path: &str, diff: &str) -> Value {
    let mut file = diff_file();
    file["old_path"] = json!(old_path);
    file["diff"] = json!(diff);
    if let Some(flag) = flag {
        file[flag] = json!(true);
    }
    file
}

#[test_case(None, Some(OLD_SIZE), Some(NEW_SIZE); "modified")]
#[test_case(Some(NEW_FILE), None, Some(NEW_SIZE); "added")]
#[test_case(Some(DELETED_FILE), Some(OLD_SIZE), None; "removed")]
fn a_binary_file_is_sized_from_its_metadata_unread(
    flag: Option<&str>,
    old: Option<u64>,
    new: Option<u64>,
) {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([changed(flag, PATH, "")]));
    for (sha, size) in [(BASE, OLD_SIZE), (HEAD, NEW_SIZE)] {
        fake.method_headers(
            Method::Head,
            &metadata(PATH_SEGMENT, sha),
            &[(SIZE_HEADER, &size.to_string())],
        );
    }

    let revisions = GitLab.file_revisions(&connection, &change(), PATH).unwrap();

    assert!(revisions.binary);
    assert_eq!((revisions.old_size, revisions.new_size), (old, new));
    let sent = fake.sent();
    let raws = [raw(PATH_SEGMENT, BASE), raw(PATH_SEGMENT, HEAD)];
    assert!(
        sent.iter().all(|sent| !raws.contains(&sent.url)),
        "{sent:?}"
    );
    let heads = sent
        .iter()
        .filter(|sent| sent.method == Method::Head)
        .count();
    assert_eq!(
        heads,
        usize::from(old.is_some()) + usize::from(new.is_some())
    );
}

#[test]
fn a_side_past_the_cap_is_sized_from_its_metadata() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([diff_file()]));
    fake.reply(&raw(PATH_SEGMENT, BASE), OK, &[], OLD_LINE.into());
    fake.reply(
        &raw(PATH_SEGMENT, HEAD),
        OK,
        &[],
        vec![b'a'; MAX_SIDE_BYTES + 1],
    );
    fake.method_headers(
        Method::Head,
        &metadata(PATH_SEGMENT, HEAD),
        &[(SIZE_HEADER, &NEW_SIZE.to_string())],
    );

    let revisions = GitLab.file_revisions(&connection, &change(), PATH).unwrap();

    assert!(revisions.too_large);
    assert_eq!(
        (revisions.old_size, revisions.new_size),
        (Some(OLD_LINE.len() as u64), Some(NEW_SIZE))
    );
}

#[test_case(None, PATH, Side::Old, Some(raw(PATH_SEGMENT, BASE)); "old_at_the_diff_base")]
#[test_case(None, PATH, Side::New, Some(raw(PATH_SEGMENT, HEAD)); "new_at_the_head")]
#[test_case(Some(RENAMED_FILE), RENAMED_FROM, Side::Old, Some(raw(RENAMED_SEGMENT, BASE)); "old_under_its_earlier_path")]
#[test_case(Some(RENAMED_FILE), RENAMED_FROM, Side::New, Some(raw(PATH_SEGMENT, HEAD)); "renamed_new_at_the_head")]
#[test_case(Some(NEW_FILE), PATH, Side::Old, None; "added_has_no_old")]
#[test_case(Some(DELETED_FILE), PATH, Side::New, None; "removed_has_no_new")]
fn revision_media_reads_each_side_raw_through_the_api(
    flag: Option<&str>,
    old_path: &str,
    side: Side,
    url: Option<String>,
) {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([changed(flag, old_path, DIFF)]));

    let media = GitLab
        .revision_media(&connection, &change(), PATH, side)
        .unwrap();

    assert_eq!(
        media
            .as_ref()
            .map(|media| (media.url.to_string(), media.credentialed)),
        url.map(|url| (url, true))
    );
}

#[test_case("src/other.rs", Reason::NotFound; "not_changed")]
#[test_case("src/../lib.rs", Reason::Invalid; "outside_the_repository")]
fn revision_media_refuses_a_file_the_merge_request_does_not_change(path: &str, reason: Reason) {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([diff_file()]));

    let refused = GitLab
        .revision_media(&connection, &change(), path, Side::New)
        .unwrap_err();

    assert_eq!(refused.reason(), reason);
}

#[test]
fn a_revision_streams_with_the_credential_and_the_range() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(DIFFS, &json!([diff_file()]));
    let url = raw(PATH_SEGMENT, HEAD);
    fake.reply(&url, OK, &[], NEW_LINE.into());
    let range = [(RANGE, FIRST_BYTES.to_owned())];
    let media = GitLab
        .revision_media(&connection, &change(), PATH, Side::New)
        .unwrap()
        .unwrap();

    GitLab
        .fetch_media(&connection, &repo(), media, &range)
        .unwrap();

    let sent = fake.sent();
    let fetched = sent.last().unwrap();
    assert_eq!(fetched.url, url);
    assert_eq!(fetched.credential_header, PRIVATE_TOKEN);
    assert_eq!(fetched.forwarded, range);
}

#[test]
fn threads_drop_system_notes_and_mark_moved_positions_outdated() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(PROJECT, &project(30));
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    let mut line_note = note(3, OTHER_ID, false);
    line_note["resolvable"] = json!(true);
    line_note["position"] = json!({
        "base_sha": BASE, "start_sha": START, "head_sha": "oldhead", "position_type": "text",
        "old_path": PATH, "new_path": PATH, "old_line": null, "new_line": 4,
    });
    fake.json(
        &format!("{MR_DISCUSSIONS}?per_page=100&page=1"),
        &json!([
            { "id": "d1", "notes": [line_note] },
            { "id": "d2", "notes": [note(4, OTHER_ID, true)] },
            { "id": "d3", "notes": [note(5, OTHER_ID, false)] },
        ]),
    );

    let threads = GitLab.threads(&connection, &change()).unwrap();

    assert_eq!(threads.len(), 1);
    let thread = &threads[0];
    assert_eq!((thread.id.as_str(), thread.line), ("d1", Some(4)));
    assert!(thread.outdated && thread.can_resolve && !thread.resolved);
}

#[test]
fn checkout_fetches_the_merge_request_ref() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));

    let source = GitLab.checkout_source(&connection, &change()).unwrap();

    assert_eq!(source.fetch_ref, "refs/merge-requests/7/head");
    assert_eq!(
        (source.head_ref.as_str(), source.head_sha.as_str()),
        ("feature", HEAD)
    );
    assert!(source.same_repository);
}

#[test]
fn creating_a_draft_puts_the_prefix_on_the_title() {
    let (fake, connection) = setup();
    let url = format!("{PROJECT}/merge_requests");
    fake.method_reply(
        Method::Post,
        &url,
        201,
        &merge_request("opened", DRAFT_TITLE),
    );

    let created = GitLab
        .create(
            &connection,
            &repo(),
            &NewChangeRequest {
                head: "feature".to_owned(),
                base: "main".to_owned(),
                title: TITLE.to_owned(),
                body: "Body".to_owned(),
                draft: true,
            },
        )
        .unwrap();

    assert!(created.draft);
    assert_eq!(
        sent_to(&fake, Method::Post, &url),
        [
            json!({ "source_branch": "feature", "target_branch": "main", "title": DRAFT_TITLE, "description": "Body" })
        ]
    );
}

#[test]
fn comments_replies_and_resolution_go_to_their_threads() {
    let (fake, connection) = setup();
    let reply = format!("{MR_DISCUSSIONS}/d1/notes");
    let thread = format!("{MR_DISCUSSIONS}/d1");
    fake.method_reply(Method::Post, MR_NOTES, 201, &note(10, VIEWER_ID, false));
    fake.method_reply(Method::Post, &reply, 201, &note(11, VIEWER_ID, false));
    fake.method_reply(Method::Put, &thread, 200, &json!({ "id": "d1" }));

    let comment = GitLab.comment(&connection, &change(), "Hi").unwrap();
    GitLab.reply(&connection, &change(), "d1", "Re").unwrap();
    GitLab
        .set_resolved(&connection, &change(), "d1", true)
        .unwrap();

    assert!(comment.can_edit);
    assert_eq!(
        comment.url.as_deref(),
        Some("https://gitlab.example.test/octo/hello/-/merge_requests/7#note_10")
    );
    assert_eq!(
        sent_to(&fake, Method::Post, MR_NOTES),
        [json!({ "body": "Hi" })]
    );
    assert_eq!(
        sent_to(&fake, Method::Post, &reply),
        [json!({ "body": "Re" })]
    );
    assert_eq!(
        sent_to(&fake, Method::Put, &thread),
        [json!({ "resolved": true })]
    );
}

#[test_case(MergeMethod::Squash, true; "squash")]
#[test_case(MergeMethod::Merge, false; "merge_commit")]
fn a_merge_names_the_head_and_whether_to_squash(method: MergeMethod, squash: bool) {
    let (fake, connection) = setup();
    fake.json(PROJECT, &project(40));
    let url = format!("{MR}/merge");
    fake.method_reply(Method::Put, &url, 200, &json!({}));

    GitLab
        .merge(
            &connection,
            &change(),
            &MergeSubmission {
                method,
                title: None,
                message: None,
                expected_head_sha: HEAD.to_owned(),
            },
        )
        .unwrap();

    assert_eq!(
        sent_to(&fake, Method::Put, &url),
        [json!({ "sha": HEAD, "squash": squash })]
    );
}

#[test_case(409, Reason::Conflict; "head_moved")]
#[test_case(405, Reason::Conflict; "not_mergeable")]
#[test_case(401, Reason::Forbidden; "not_permitted")]
fn a_refused_merge_says_why(status: u16, reason: Reason) {
    let (fake, connection) = setup();
    fake.json(PROJECT, &project(40));
    fake.method_reply(
        Method::Put,
        &format!("{MR}/merge"),
        status,
        &json!({ "message": "Nope" }),
    );

    let error = GitLab
        .merge(
            &connection,
            &change(),
            &MergeSubmission {
                method: MergeMethod::Merge,
                title: None,
                message: None,
                expected_head_sha: HEAD.to_owned(),
            },
        )
        .unwrap_err();

    assert_eq!(error.reason(), reason);
}

#[test]
fn a_merge_method_the_project_refuses_is_invalid() {
    let (fake, connection) = setup();
    fake.json(PROJECT, &project(40));

    let error = GitLab
        .merge(
            &connection,
            &change(),
            &MergeSubmission {
                method: MergeMethod::Rebase,
                title: None,
                message: None,
                expected_head_sha: HEAD.to_owned(),
            },
        )
        .unwrap_err();

    assert_eq!(error.to_string(), METHOD_REFUSED);
    assert!(writes(&fake).is_empty());
}

#[test]
fn an_edited_title_keeps_the_draft_prefix() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", DRAFT_TITLE));
    fake.method_reply(Method::Put, MR, 200, &merge_request("opened", DRAFT_TITLE));

    GitLab
        .edit(
            &connection,
            &change(),
            &ChangeRequestEdit {
                title: Some("Better".to_owned()),
                body: Some("Text".to_owned()),
            },
        )
        .unwrap();

    assert_eq!(
        sent_to(&fake, Method::Put, MR),
        [json!({ "title": "Draft: Better", "description": "Text" })]
    );
}

#[test_case(VIEWER_ID, None; "own")]
#[test_case(OTHER_ID, Some(NOT_OWN); "someone_elses")]
fn only_an_own_note_is_edited(author: u64, refused: Option<&str>) {
    let (fake, connection) = setup();
    let url = format!("{MR_NOTES}/12");
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    fake.json(&url, &note(12, author, false));
    fake.method_reply(Method::Put, &url, 200, &note(12, author, false));
    fake.method_reply(Method::Delete, &url, 204, &json!({}));

    let edited = GitLab.edit_comment(&connection, &change(), "12", "New");
    let deleted = GitLab.delete_comment(&connection, &change(), "12");

    assert_eq!(
        edited.err().map(|error| error.to_string()).as_deref(),
        refused
    );
    assert_eq!(
        deleted.err().map(|error| error.to_string()).as_deref(),
        refused
    );
    let changed = if refused.is_none() { 1 } else { 0 };
    assert_eq!(sent_to(&fake, Method::Put, &url).len(), changed);
    assert_eq!(sent_to(&fake, Method::Delete, &url).len(), changed);
}

#[test]
fn a_note_of_another_merge_request_is_not_found() {
    let (_fake, connection) = setup();

    let error = GitLab
        .edit_comment(&connection, &change(), "99", "New")
        .unwrap_err();

    assert_eq!(error.reason(), Reason::NotFound);
}

#[test]
fn a_reaction_on_the_description_awards_an_emoji() {
    let (fake, connection) = setup();
    let url = format!("{MR}/award_emoji");
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    fake.json(&format!("{url}?per_page=100"), &json!([]));
    fake.method_reply(Method::Post, &url, 201, &json!({}));

    GitLab
        .react(
            &connection,
            &change(),
            &ReactionChange {
                subject: None,
                reaction: Reaction::Hooray,
                on: true,
            },
        )
        .unwrap();

    assert_eq!(
        sent_to(&fake, Method::Post, &url),
        [json!({ "name": "tada" })]
    );
}

#[test]
fn taking_back_a_reaction_on_a_note_deletes_the_viewers_award() {
    let (fake, connection) = setup();
    let awards = format!("{MR_NOTES}/12/award_emoji");
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    fake.json(&format!("{MR_NOTES}/12"), &note(12, OTHER_ID, false));
    fake.json(
        &format!("{awards}?per_page=100"),
        &json!([
            { "id": 30, "name": "heart", "user": user(OTHER_ID, OTHER) },
            { "id": 31, "name": "heart", "user": user(VIEWER_ID, VIEWER) },
        ]),
    );
    fake.method_reply(Method::Delete, &format!("{awards}/31"), 204, &json!({}));

    GitLab
        .react(
            &connection,
            &change(),
            &ReactionChange {
                subject: Some("12".to_owned()),
                reaction: Reaction::Heart,
                on: false,
            },
        )
        .unwrap();

    assert_eq!(writes(&fake), [(Method::Delete, format!("{awards}/31"))]);
}

#[test]
fn reviewer_candidates_list_current_reviewers_first_without_the_author() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(
        &format!("{PROJECT}/users?per_page=100"),
        &json!([
            user(OTHER_ID, OTHER),
            user(VIEWER_ID, VIEWER),
            user(OTHER_ID + 1, "hubot")
        ]),
    );

    let listing = GitLab
        .reviewer_candidates(&connection, &change(), "")
        .unwrap();

    let logins: Vec<_> = listing
        .items
        .iter()
        .map(|item| item.login.as_str())
        .collect();
    assert_eq!(logins, ["hubot", VIEWER]);
    assert!(!listing.truncated);
}

#[test_case(&[], &["hubot"], vec![0]; "removing_the_last_clears_the_set")]
#[test_case(&[OTHER], &[], vec![OTHER_ID + 1, OTHER_ID]; "adding_keeps_the_rest")]
fn reviewers_replace_the_whole_set(add: &[&str], remove: &[&str], ids: Vec<u64>) {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(
        &format!("{PROJECT}/users?per_page=100&search={OTHER}"),
        &json!([user(OTHER_ID, OTHER)]),
    );
    fake.method_reply(Method::Put, MR, 200, &merge_request("opened", TITLE));
    let targets = |logins: &[&str]| {
        logins
            .iter()
            .map(|login| ReviewerTarget {
                login: (*login).to_owned(),
                team: false,
            })
            .collect()
    };

    GitLab
        .set_reviewers(
            &connection,
            &change(),
            &ReviewerChange {
                add: targets(add),
                remove: targets(remove),
            },
        )
        .unwrap();

    assert_eq!(
        sent_to(&fake, Method::Put, MR),
        [json!({ "reviewer_ids": ids })]
    );
}

#[test]
fn a_team_cannot_be_asked_to_review() {
    let (fake, connection) = setup();

    let error = GitLab
        .set_reviewers(
            &connection,
            &change(),
            &ReviewerChange {
                add: vec![ReviewerTarget {
                    login: "octo/core".to_owned(),
                    team: true,
                }],
                remove: Vec::new(),
            },
        )
        .unwrap_err();

    assert_eq!(error.to_string(), NO_TEAMS);
    assert!(fake.sent().is_empty());
}

#[test]
fn labels_are_added_and_removed_in_one_edit() {
    let (fake, connection) = setup();
    fake.method_reply(Method::Put, MR, 200, &merge_request("opened", TITLE));
    fake.json(
        &format!("{PROJECT}/labels?per_page=100"),
        &json!([{ "name": "bug", "color": "#d9534f", "description": "Broken" }]),
    );

    GitLab
        .set_labels(
            &connection,
            &change(),
            &LabelChange {
                add: vec!["bug".to_owned(), "ui".to_owned()],
                remove: vec!["wontfix".to_owned()],
            },
        )
        .unwrap();
    let candidates = GitLab.label_candidates(&connection, &repo()).unwrap();

    assert_eq!(
        sent_to(&fake, Method::Put, MR),
        [json!({ "add_labels": "bug,ui", "remove_labels": "wontfix" })]
    );
    assert_eq!(candidates.items[0].color.as_deref(), Some("d9534f"));
}

#[test_case(UpdateMethod::Rebase, HEAD, None; "rebases")]
#[test_case(UpdateMethod::Rebase, "oldhead", Some(HEAD_MOVED); "head_moved")]
#[test_case(UpdateMethod::Merge, HEAD, Some(ONLY_REBASE); "merge_is_not_offered")]
fn the_branch_is_brought_up_to_date_by_rebasing(
    method: UpdateMethod,
    expected: &str,
    refused: Option<&str>,
) {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    let url = format!("{MR}/rebase");
    fake.method_reply(
        Method::Put,
        &url,
        202,
        &json!({ "rebase_in_progress": true }),
    );

    let result = GitLab.update_branch(
        &connection,
        &change(),
        &BranchUpdate {
            method,
            expected_head_sha: expected.to_owned(),
        },
    );

    assert_eq!(
        result.err().map(|error| error.to_string()).as_deref(),
        refused
    );
    assert_eq!(
        sent_to(&fake, Method::Put, &url).len(),
        usize::from(refused.is_none())
    );
}

#[test_case("merged", Some(HEAD), HEAD, None, true; "deletes")]
#[test_case("opened", Some(HEAD), HEAD, Some(STILL_OPEN), false; "still_open")]
#[test_case("merged", Some("newer"), HEAD, Some(HEAD_MOVED), false; "head_moved")]
#[test_case("merged", None, HEAD, None, false; "already_gone")]
fn a_branch_is_deleted_only_when_done_and_unmoved(
    state: &str,
    branch_head: Option<&str>,
    expected: &str,
    refused: Option<&str>,
    deleted: bool,
) {
    let (fake, connection) = setup();
    let branch = format!("{PROJECT}/repository/branches/feature");
    fake.json(MR, &merge_request(state, TITLE));
    fake.json(PROJECT, &project(30));
    if let Some(head) = branch_head {
        fake.json(&branch, &json!({ "commit": { "id": head } }));
    }
    fake.method_reply(Method::Delete, &branch, 204, &json!({}));

    let result = GitLab.delete_branch(&connection, &change(), expected);

    assert_eq!(
        result.err().map(|error| error.to_string()).as_deref(),
        refused
    );
    assert_eq!(
        sent_to(&fake, Method::Delete, &branch).len(),
        usize::from(deleted)
    );
}

#[test]
fn auto_merge_is_armed_through_the_merge_and_disarmed_by_cancelling() {
    let (fake, connection) = setup();
    fake.json(MR, &merge_request("opened", TITLE));
    fake.json(PROJECT, &project(40));
    let merge = format!("{MR}/merge");
    let cancel = format!("{MR}/cancel_merge_when_pipeline_succeeds");
    fake.method_reply(Method::Put, &merge, 200, &json!({}));
    fake.method_reply(Method::Post, &cancel, 201, &json!({}));

    for method in [Some(MergeMethod::Squash), None] {
        GitLab
            .set_auto_merge(
                &connection,
                &change(),
                &AutoMergeChange {
                    method,
                    expected_head_sha: HEAD.to_owned(),
                },
            )
            .unwrap();
    }

    assert_eq!(
        sent_to(&fake, Method::Put, &merge),
        [json!({ "sha": HEAD, "squash": true, "merge_when_pipeline_succeeds": true })]
    );
    assert_eq!(sent_to(&fake, Method::Post, &cancel), [json!({})]);
}

#[test]
fn reverting_and_approving_workflows_are_not_offered() {
    let (fake, connection) = setup();

    let revert = GitLab.revert(&connection, &change()).unwrap_err();
    let workflows = GitLab
        .approve_workflows(&connection, &change(), HEAD)
        .unwrap_err();

    assert_eq!(revert.reason(), Reason::Unsupported);
    assert_eq!(workflows.reason(), Reason::Unsupported);
    assert!(fake.sent().is_empty());
}

#[test]
fn a_number_suggests_that_issue_first_then_title_matches() {
    let (fake, connection) = setup();
    let issue = |iid: u64, title: &str| {
        json!({ "iid": iid, "title": title, "web_url": format!("https://{HOST}/{REPO}/-/issues/{iid}"),
                "state": "opened", "created_at": WHEN, "updated_at": WHEN })
    };
    let issues = format!("{PROJECT}/issues?per_page=8&order_by=updated_at&sort=desc");
    fake.json(
        &format!("{issues}&iids%5B%5D=12"),
        &json!([issue(12, "Twelve")]),
    );
    fake.json(
        &format!("{issues}&search=12&in=title"),
        &json!([issue(3, "Fix 12 things"), issue(12, "Twelve")]),
    );

    let references = References::references(&GitLab, &connection, &repo(), "#", "12").unwrap();

    let numbers: Vec<_> = references
        .iter()
        .map(|reference| reference.number)
        .collect();
    assert_eq!(numbers, [12, 3]);
    assert_eq!(references[0].state, ReferenceState::Open);
}

#[test]
fn merge_request_references_say_whether_they_are_drafts() {
    let (fake, connection) = setup();
    fake.json(
        &format!("{PROJECT}/merge_requests?per_page=8&order_by=updated_at&sort=desc"),
        &json!([merge_request("merged", DRAFT_TITLE)]),
    );

    let references = References::references(&GitLab, &connection, &repo(), "!", "").unwrap();

    assert_eq!(references[0].title, TITLE);
    assert!(references[0].draft);
    assert_eq!(references[0].state, ReferenceState::Merged);
}

#[test]
fn a_project_without_issues_suggests_none() {
    let (fake, connection) = setup();
    fake.reply(
        &format!("{PROJECT}/issues?per_page=8&order_by=updated_at&sort=desc"),
        403,
        &[],
        b"{\"message\":\"403 Forbidden\"}".to_vec(),
    );

    assert!(
        References::references(&GitLab, &connection, &repo(), "#", "")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_unknown_sigil_is_invalid() {
    let (_fake, connection) = setup();

    let error = References::references(&GitLab, &connection, &repo(), "@", "").unwrap_err();

    assert_eq!(error.to_string(), UNKNOWN_SIGIL);
}

#[test]
fn mentions_are_project_members() {
    let (fake, connection) = setup();
    fake.json(
        &format!("{PROJECT}/users?per_page=100&search=mo"),
        &json!([user(OTHER_ID, OTHER)]),
    );

    let mentions = GitLab.mentions(&connection, &repo(), " mo ").unwrap();

    assert_eq!(mentions[0].login, OTHER);
}

#[test]
fn repositories_are_the_accounts_projects_by_activity() {
    let (fake, connection) = setup();
    fake.json(
        "https://gitlab.example.test/api/v4/projects?membership=true&order_by=last_activity_at&sort=desc&per_page=30&page=1&search=hel",
        &json!([project(30)]),
    );

    let page = GitLab
        .search_repositories(&connection, "hel", None)
        .unwrap();

    let found = &page.items[0];
    assert_eq!(found.path.as_str(), REPO);
    assert!(found.private);
    assert_eq!(
        found.clone_urls.ssh.as_deref(),
        Some("git@gitlab.example.test:octo/hello.git")
    );
}

#[test]
fn owners_are_the_account_then_its_groups() {
    let (fake, connection) = setup();
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    fake.json(
        "https://gitlab.example.test/api/v4/namespaces/octo",
        &json!({ "id": 77 }),
    );
    fake.json(
        "https://gitlab.example.test/api/v4/groups?min_access_level=30&order_by=path&per_page=100&page=1",
        &json!([{ "id": 88, "full_path": "octo-org/web", "name": "Web" }]),
    );

    let owners = GitLab.owners(&connection).unwrap();

    let found: Vec<_> = owners
        .iter()
        .map(|owner| (owner.id.as_str(), owner.login.as_str(), owner.kind))
        .collect();
    assert_eq!(
        found,
        [
            ("77", VIEWER, OwnerKind::User),
            ("88", "octo-org/web", OwnerKind::Group)
        ]
    );
}

#[test_case(201, None; "created")]
#[test_case(400, Some(Reason::Conflict); "name_taken")]
fn a_project_is_created_in_a_namespace(status: u16, refused: Option<Reason>) {
    let (fake, connection) = setup();
    let url = "https://gitlab.example.test/api/v4/projects";
    let answer = if status == 201 {
        project(50)
    } else {
        json!({ "message": { "name": ["has already been taken"] } })
    };
    fake.method_reply(Method::Post, url, status, &answer);

    let result = GitLab.create_repository(
        &connection,
        &NewRepository {
            owner: "77".to_owned(),
            name: "hello".to_owned(),
            private: true,
            description: None,
        },
    );

    assert_eq!(result.err().map(|error| error.reason()), refused);
    assert_eq!(
        sent_to(&fake, Method::Post, url),
        [json!({ "name": "hello", "path": "hello", "namespace_id": 77, "visibility": "private" })]
    );
}

#[test_case("https://gitlab.example.test/uploads/abc123/shot.png", Some("projects/octo%2Fhello/uploads/abc123/shot.png"); "from_the_host_root")]
#[test_case("https://gitlab.example.test/octo/hello/uploads/abc123/a%20b.png", Some("projects/octo%2Fhello/uploads/abc123/a%20b.png"); "from_the_project")]
#[test_case("https://gitlab.example.test/-/project/42/uploads/abc123/shot.png", Some("projects/42/uploads/abc123/shot.png"); "by_project_id")]
#[test_case("https://elsewhere.test/uploads/abc123/shot.png", None; "another_host")]
#[test_case("https://gitlab.example.test/other/repo/uploads/abc123/shot.png", None; "another_project")]
#[test_case("https://gitlab.example.test/octo/hello/-/raw/main/shot.png", None; "not_an_upload")]
#[test_case("https://gitlab.example.test/uploads/abc123/%2E%2E%2f%2e%2e%2Fusers", None; "encoded_dots_in_the_file")]
#[test_case("https://gitlab.example.test/uploads/abc123/a%5Cb.png", None; "encoded_backslash_in_the_file")]
#[test_case("https://gitlab.example.test/uploads/abc%2F123/shot.png", None; "encoded_slash_in_the_secret")]
fn uploads_are_read_through_the_api(url: &str, source: Option<&str>) {
    let (_fake, connection) = setup();

    let request = GitLab
        .media_request(&connection, &repo(), &Url::parse(url).unwrap())
        .unwrap();

    assert_eq!(
        request.as_ref().map(|request| request.url.to_string()),
        source.map(|path| format!("https://gitlab.example.test/api/v4/{path}"))
    );
    assert!(request.is_none_or(|request| request.credentialed));
}

fn issue_json(iid: u64) -> Value {
    json!({
        "iid": iid, "title": format!("Issue {iid}"), "web_url": format!("https://{HOST}/{REPO}/-/issues/{iid}"),
        "state": "opened", "author": user(OTHER_ID, OTHER), "assignees": [user(VIEWER_ID, VIEWER)],
        "labels": ["bug"], "description": "Body", "issue_type": "issue", "created_at": WHEN, "updated_at": WHEN,
    })
}

#[test]
fn an_empty_issue_search_lists_the_accounts_open_issues() {
    let (fake, connection) = setup();
    fake.json(
        &format!("{PROJECT}/issues?state=opened&order_by=updated_at&sort=desc&per_page=25&page=1&scope=assigned_to_me"),
        &json!([issue_json(4)]),
    );

    let page = GitLab.search(&connection, Some(&repo()), "", None).unwrap();

    let issue = &page.items[0];
    assert_eq!(issue.key, "octo/hello#4");
    assert_eq!(issue.assignee.as_ref().unwrap().login, VIEWER);
    assert_eq!(issue.kind, None);
}

#[test]
fn an_issue_number_is_found_before_title_matches() {
    let (fake, connection) = setup();
    fake.json(
        &format!("{PROJECT}/issues?iids%5B%5D=9"),
        &json!([issue_json(9)]),
    );
    fake.json(
        &format!("{PROJECT}/issues?state=opened&order_by=updated_at&sort=desc&per_page=25&page=1&search=%239&in=title"),
        &json!([issue_json(5), issue_json(9)]),
    );

    let page = GitLab
        .search(&connection, Some(&repo()), "#9", None)
        .unwrap();

    let keys: Vec<_> = page.items.iter().map(|issue| issue.key.as_str()).collect();
    assert_eq!(keys, ["octo/hello#9", "octo/hello#5"]);
}

#[test]
fn an_issue_reads_its_notes_without_system_ones() {
    let (fake, connection) = setup();
    fake.json(&format!("{PROJECT}/issues/4"), &issue_json(4));
    fake.json(
        &format!("{PROJECT}/issues/4/notes?order_by=created_at&sort=asc&per_page=100"),
        &json!([note(1, OTHER_ID, true), note(2, OTHER_ID, false)]),
    );

    let detail = GitLab.issue(&connection, Some(&repo()), "#4").unwrap();

    assert_eq!(detail.body, "Body");
    assert_eq!(detail.comments_list.len(), 1);
    assert_eq!(
        detail.comments_list[0].url.as_deref(),
        Some("https://gitlab.example.test/octo/hello/-/issues/4#note_2")
    );
}

#[test]
fn a_search_reads_each_project_and_keeps_errors_per_project() {
    let (fake, connection) = setup();
    let mut conflicted = merge_request("opened", TITLE);
    conflicted["has_conflicts"] = json!(true);
    fake.json(USER, &user(VIEWER_ID, VIEWER));
    fake.json(
        &format!("{PROJECT}/merge_requests?state=opened&order_by=updated_at&sort=desc&with_labels_details=true&per_page=50&page=1"),
        &json!([conflicted]),
    );
    let query: SearchQuery =
        serde_json::from_value(json!({ "repos": [REPO, "octo/gone"] })).unwrap();

    let result = GitLab.search_change_requests(&connection, &query).unwrap();

    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].repo.as_str(), REPO);
    assert_eq!(result.entries[0].mergeable, Some(Mergeable::Conflicted));
    assert_eq!(result.errors_by_repo["octo/gone"].reason, Reason::NotFound);
}

#[test]
fn stats_count_lines_from_the_diffs() {
    let (fake, connection) = setup();
    fake.json(DIFFS, &json!([diff_file()]));

    let stats = GitLab.stats(&connection, &[change()]).unwrap();

    assert_eq!(
        (
            stats[0].additions,
            stats[0].deletions,
            stats[0].changed_files
        ),
        (Some(1), Some(1), Some(1))
    );
}

#[test]
fn a_refusal_reads_gitlabs_own_words() {
    let (fake, connection) = setup();
    fake.reply(
        USER,
        401,
        &[],
        b"{\"error\":\"invalid_token\",\"error_description\":\"Token expired\"}".to_vec(),
    );

    let error = GitLab.probe(&connection).unwrap_err();

    assert!(matches!(error, IntegrationError::Unauthorized(message) if message == "Token expired"));
}
