use std::fs;
use std::path::Path;

use caudra_files::fs::confined::MAX_FILE_BYTES;
use caudra_files::scm::ops::INVALID_ID;
use caudra_files::scm::repo::{
    Commit, INVALID_REVISION, LineStats, NOT_A_FOLDER, Resolved, RevisionKind, TOO_LARGE_TO_COMPARE,
};
use http::StatusCode;
use serde_json::{Value, json};
use test_case::test_case;

use super::super::compare::CompareReply;
use super::super::git::CommitFile;
use super::{CHANGED, FEATURE, FILE, Fixture, MAIN, NEW_FILE, ORIGINAL, SECOND, TWO_LINES, git};

const COMPARE_FIXTURE: &str = "web/src/workbench/fixtures/compare.json";
const LOOSE: &str = "loose.txt";
const LOOSE_TEXT: &str = "nothing like the others\n";
const LEFT: &str = "left";
const RIGHT: &str = "right";
const LEFT_FILE: &str = "left/shared.txt";
const RIGHT_FILE: &str = "right/shared.txt";
const UNKNOWN_BRANCH: &str = "no-such-branch";
const MISSING_FOLDER: &str = "missing";
const MODIFIED: &str = "M";
const ADDED: &str = "A";
const DELETED: &str = "D";
const ORPHAN: &str = "orphan";

/// `main` and `feature` both moved on from the first commit: `feature`
/// changed [`FILE`] and `main` added [`NEW_FILE`]. Returns the first commit
/// and `main`'s tip, with `main` checked out.
fn diverged() -> (Fixture, String, String) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let initial = fixture.head();
    git(root, &["switch", "-qc", FEATURE]);
    fixture.commit_file(CHANGED, SECOND);
    git(root, &["switch", "-q", MAIN]);
    fs::write(root.join(NEW_FILE), ORIGINAL).unwrap();
    git(root, &["add", NEW_FILE]);
    git(root, &["commit", "-qm", SECOND]);
    let main = fixture.head();
    (fixture, initial, main)
}

fn listed(reply: &Value) -> Vec<(&str, &str)> {
    reply["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["path"].as_str().unwrap(),
                file["status"].as_str().unwrap(),
            )
        })
        .collect()
}

#[test_case("", false, &[(FILE, MODIFIED)] ; "since_the_merge_base")]
#[test_case("&direct=true", true, &[(FILE, MODIFIED), (NEW_FILE, DELETED)] ; "direct")]
fn two_branches_compare_since_they_met_unless_direct(
    direct: &str,
    against_base: bool,
    files: &[(&str, &str)],
) {
    let (fixture, initial, main) = diverged();

    let reply = fixture.json(&format!("git/compare?base={MAIN}&head={FEATURE}{direct}"));

    assert_eq!(
        reply["base"],
        json!({"id": main, "name": MAIN, "kind": "branch"})
    );
    assert_eq!(reply["head"]["name"], FEATURE);
    assert_eq!(reply["merge_base"], initial.as_str());
    assert_eq!((&reply["ahead"], &reply["behind"]), (&json!(1), &json!(1)));
    assert_eq!(reply["commits"][0]["summary"], SECOND);
    assert_eq!(reply["commits"].as_array().unwrap().len(), 1);
    assert_eq!(reply["commits_truncated"], false);
    let old_id = if against_base { &main } else { &initial };
    assert_eq!(reply["old_id"], old_id.as_str());
    assert_eq!(listed(&reply), files);
}

#[test_case((); "files_only")]
fn a_files_only_compare_walks_no_commits(_: ()) {
    let (fixture, initial, _) = diverged();

    let reply = fixture.json(&format!(
        "git/compare?base={MAIN}&head={FEATURE}&files_only=true"
    ));

    assert_eq!(reply["commits"], json!([]));
    assert_eq!(
        (&reply["ahead"], &reply["behind"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(reply["merge_base"], initial.as_str());
    assert_eq!(listed(&reply), [(FILE, MODIFIED)]);
}

#[test_case("", true, &[] ; "since_they_met")]
#[test_case("&direct=true", false, &[(FILE, MODIFIED)] ; "direct")]
fn unrelated_histories_list_files_only_directly(
    direct: &str,
    no_merge_base: bool,
    files: &[(&str, &str)],
) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    git(root, &["switch", "-q", "--orphan", ORPHAN]);
    fs::write(root.join(FILE), CHANGED).unwrap();
    git(root, &["add", FILE]);
    git(root, &["commit", "-qm", ORPHAN]);

    let reply = fixture.json(&format!("git/compare?base={MAIN}&head={ORPHAN}{direct}"));

    assert_eq!(reply["merge_base"], Value::Null);
    assert_eq!(reply["no_merge_base"], no_merge_base);
    assert_eq!(listed(&reply), files);
}

#[test_case("", false, &[(FILE, MODIFIED), (LOOSE, ADDED)] ; "since_head_left_base")]
#[test_case("&direct=true", true, &[(FILE, MODIFIED), (LOOSE, ADDED), (NEW_FILE, DELETED)] ; "direct")]
fn the_working_tree_compares_with_a_branch(
    direct: &str,
    against_base: bool,
    files: &[(&str, &str)],
) {
    let (fixture, initial, main) = diverged();
    let root = fixture.root.path();
    git(root, &["switch", "-q", FEATURE]);
    fs::write(root.join(FILE), TWO_LINES).unwrap();
    fs::write(root.join(LOOSE), LOOSE_TEXT).unwrap();

    let reply = fixture.json(&format!("git/compare?base={MAIN}{direct}"));

    assert_eq!(reply["head"], Value::Null);
    assert_eq!(reply["commits"], json!([]));
    assert_eq!(reply["ahead"], Value::Null);
    let old_id = if against_base { &main } else { &initial };
    assert_eq!(reply["old_id"], old_id.as_str());
    assert_eq!(listed(&reply), files);
    let diff = fixture.json(&format!(
        "git/diff?target=compare&base={old_id}&path={FILE}"
    ));
    assert_eq!(
        (diff["old"].as_str(), diff["new"].as_str()),
        (Some(ORIGINAL), Some(TWO_LINES))
    );
    let blob = fixture.get(&format!(
        "git/blob?target=compare&base={old_id}&path={LOOSE}&side=new"
    ));
    assert_eq!(blob.body, LOOSE_TEXT);
}

#[test_case((); "working_tree_against_a_branch")]
fn the_working_tree_as_base_reads_against_nothing_older(_: ()) {
    let (fixture, _, _) = diverged();
    fs::write(fixture.root.path().join(FILE), TWO_LINES).unwrap();

    let reply = fixture.json(&format!("git/compare?head={FEATURE}"));

    assert_eq!(reply["base"], Value::Null);
    assert_eq!(reply["old_id"], Value::Null);
    assert_eq!(reply["merge_base"], Value::Null);
    assert_eq!(listed(&reply), [(FILE, MODIFIED), (NEW_FILE, DELETED)]);
}

#[test_case((); "left_and_right")]
fn two_folders_compare_by_full_path(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    for (folder, file, text) in [(LEFT, LEFT_FILE, ORIGINAL), (RIGHT, RIGHT_FILE, CHANGED)] {
        fs::create_dir(root.join(folder)).unwrap();
        fs::write(root.join(file), text).unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", SECOND]);
    let head = fixture.head();

    let reply = fixture.json(&format!(
        "git/compare?base={MAIN}&head={MAIN}&base_path={LEFT}&head_path={RIGHT}"
    ));

    assert_eq!(
        reply["files"],
        json!([{"path": RIGHT_FILE, "from": LEFT_FILE, "status": MODIFIED, "stats": {"additions": 1, "deletions": 1}}])
    );
    assert_eq!(reply["commits"], json!([]));
    assert_eq!(reply["merge_base"], Value::Null);
    let diff = fixture.json(&format!(
        "git/diff?target=compare&base={head}&revision={head}&path={RIGHT_FILE}&from={LEFT_FILE}"
    ));
    assert_eq!(
        (diff["old"].as_str(), diff["new"].as_str()),
        (Some(ORIGINAL), Some(CHANGED))
    );
}

#[test_case("git/compare?base=main:hello.txt", StatusCode::BAD_REQUEST, INVALID_REVISION ; "path_in_revision")]
#[test_case("git/compare?base=no-such-branch", StatusCode::NOT_FOUND, UNKNOWN_BRANCH ; "unknown_revision")]
#[test_case("git/compare?base=main&base_path=missing&head_path=missing", StatusCode::NOT_FOUND, MISSING_FOLDER ; "missing_folder")]
#[test_case("git/compare?base=main&base_path=hello.txt&head_path=hello.txt", StatusCode::BAD_REQUEST, NOT_A_FOLDER ; "file_as_folder")]
#[test_case("git/compare?base=main&base_path=../outside", StatusCode::FORBIDDEN, "" ; "unconfined_folder")]
#[test_case("git/diff?target=compare&base=main&path=hello.txt", StatusCode::BAD_REQUEST, INVALID_ID ; "diff_side_not_an_id")]
fn a_compare_that_cannot_be_read_is_refused(suffix: &str, status: StatusCode, message: &str) {
    let fixture = Fixture::new();

    let reply = fixture.get(suffix);

    assert_eq!(reply.status, status, "{}", reply.body);
    assert!(reply.body.contains(message), "{}", reply.body);
}

#[test_case((); "file_past_the_limit")]
fn a_working_tree_too_large_to_compare_is_refused(_: ()) {
    let fixture = Fixture::new();
    fs::write(
        fixture.root.path().join(LOOSE),
        vec![b'a'; MAX_FILE_BYTES as usize + 1],
    )
    .unwrap();

    let reply = fixture.get(&format!("git/compare?base={MAIN}"));

    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert!(reply.body.contains(TOO_LARGE_TO_COMPARE), "{}", reply.body);
}

#[test_case((); "compare_contract")]
fn write_and_check_compare_contract_fixture(_: ()) {
    let base = "a".repeat(40);
    let head = "b".repeat(40);
    let commit = Commit {
        id: head.clone(),
        summary: SECOND.to_owned(),
        body: None,
        author: "Test".to_owned(),
        email: "test@example.invalid".to_owned(),
        committed: 1,
        parents: vec![base.clone()],
    };
    let files = || {
        vec![
            CommitFile {
                path: RIGHT_FILE.to_owned(),
                from: Some(LEFT_FILE.to_owned()),
                status: MODIFIED.to_owned(),
                stats: Some(LineStats {
                    additions: 1,
                    deletions: 1,
                }),
            },
            CommitFile {
                path: LOOSE.to_owned(),
                from: None,
                status: ADDED.to_owned(),
                stats: None,
            },
        ]
    };
    let value = json!({
        "branches": CompareReply {
            base: Some(Resolved { id: base.clone(), name: MAIN.to_owned(), kind: RevisionKind::Branch }),
            head: Some(Resolved { id: head.clone(), name: FEATURE.to_owned(), kind: RevisionKind::Tag }),
            merge_base: Some(base.clone()),
            no_merge_base: false,
            ahead: Some(1),
            behind: None,
            commits: vec![commit],
            commits_truncated: true,
            old_id: Some(base.clone()),
            files: files(),
            truncated: true,
            total: 3,
        },
        "working": CompareReply {
            base: None,
            head: Some(Resolved { id: head, name: SECOND.to_owned(), kind: RevisionKind::Commit }),
            merge_base: None,
            no_merge_base: false,
            ahead: None,
            behind: None,
            commits: vec![],
            commits_truncated: false,
            old_id: None,
            files: files(),
            truncated: false,
            total: 2,
        },
    });
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMPARE_FIXTURE);
    if std::env::var_os("UPDATE_WORKBENCH_FIXTURES").is_some() {
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}
