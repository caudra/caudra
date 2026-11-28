use std::fs;

use caudra_diff::wire::content_hash;
use caudra_files::scm::repo::{HUNK_OUTSIDE, NO_HUNK_SIDE, STALE_HUNK};
use http::StatusCode;
use serde_json::{Value, json};
use test_case::test_case;

use super::super::git::{HUNK_TARGET, PATHS_REQUIRED};
use super::{FILE, Fixture, RENAMED, git};

const TWELVE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
const TWO_CHANGES: &str = "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n10\neleven\n12\n";
const FIRST_CHANGE: &str = "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
const LAST_CHANGE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\neleven\n12\n";
const HUNK: &str = "git/hunk";
const WORKING: &str = "working";
const STAGED: &str = "staged";
const STAGE: &str = "stage";
const UNSTAGE: &str = "unstage";
const REVERT: &str = "revert";
const NOWHERE: &str = "nowhere.txt";
const OLD_ROWS: [&str; 3] = ["=", "~", "-"];
const NEW_ROWS: [&str; 3] = ["=", "~", "+"];
const NOT_MOVED: &str = "the hunk did not land where its action puts it";

/// [`FILE`] committed as [`TWELVE`] and changed to [`TWO_CHANGES`] on disk,
/// and in the index too when `staged`.
fn changed(staged: bool) -> Fixture {
    let fixture = Fixture::new();
    fixture.commit_file(TWELVE, "twelve");
    fs::write(fixture.root.path().join(FILE), TWO_CHANGES).unwrap();
    if staged {
        git(fixture.root.path(), &["add", FILE]);
    }
    fixture
}

/// A request for hunk `nth` of the diff `git/diff` returns for `target`,
/// its line ranges counted from the structure's rows the way a client counts
/// them.
fn request(fixture: &Fixture, target: &str, action: &str, from: Option<&str>, nth: usize) -> Value {
    let path = if from.is_some() { RENAMED } else { FILE };
    let from_query = from.map(|from| format!("&from={from}")).unwrap_or_default();
    let diff = fixture.json(&format!("git/diff?path={path}&target={target}{from_query}"));
    let structure = &diff["structure"];
    let hunk = &structure["hunks"][nth];
    let count = |marks: [&str; 3]| {
        hunk["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| marks.contains(&row[0].as_str().unwrap()))
            .count()
    };
    json!({
        "path": path,
        "from": from,
        "target": target,
        "action": action,
        "before": [hunk["before_start"], count(OLD_ROWS)],
        "after": [hunk["after_start"], count(NEW_ROWS)],
        "old_hash": structure["old_hash"],
        "new_hash": structure["new_hash"],
    })
}

fn moved(fixture: &Fixture, body: Value) {
    let reply = fixture.post(HUNK, body);
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
}

fn index(fixture: &Fixture, path: &str) -> String {
    git(fixture.root.path(), &["show", &format!(":{path}")])
}

#[test_case(WORKING, STAGE, 0, FIRST_CHANGE, TWO_CHANGES ; "stage the first hunk")]
#[test_case(WORKING, STAGE, 1, LAST_CHANGE, TWO_CHANGES ; "stage the last hunk")]
#[test_case(STAGED, UNSTAGE, 0, LAST_CHANGE, TWO_CHANGES ; "unstage the first hunk")]
#[test_case(WORKING, REVERT, 1, TWELVE, FIRST_CHANGE ; "revert the last hunk")]
fn a_hunk_moves_through_the_diff_it_was_read_from(
    target: &str,
    action: &str,
    nth: usize,
    staged: &str,
    working: &str,
) {
    let fixture = changed(target == STAGED);

    moved(&fixture, request(&fixture, target, action, None, nth));

    assert_eq!(
        [index(&fixture, FILE), fixture.read_file()],
        [staged, working],
        "{NOT_MOVED}"
    );
}

#[test]
fn staging_one_hunk_of_two_leaves_the_file_staged_and_unstaged() {
    let fixture = changed(false);

    moved(&fixture, request(&fixture, WORKING, STAGE, None, 0));

    let status = fixture.json("git/status");
    let listed = |section: &str| status[section].as_array().unwrap().len();
    assert_eq!([listed(STAGED), listed("unstaged")], [1, 1], "{status}");
}

#[test]
fn a_hunk_unstages_across_a_staged_rename() {
    let fixture = changed(false);
    let root = fixture.root.path();
    fs::rename(root.join(FILE), root.join(RENAMED)).unwrap();
    git(root, &["add", "-A"]);

    moved(&fixture, request(&fixture, STAGED, UNSTAGE, Some(FILE), 0));

    assert_eq!(index(&fixture, RENAMED), LAST_CHANGE, "{NOT_MOVED}");
}

#[test]
fn a_hunk_of_a_diff_that_changed_is_stale() {
    let fixture = changed(false);
    let body = request(&fixture, WORKING, STAGE, None, 0);
    fs::write(fixture.root.path().join(FILE), TWELVE).unwrap();

    fixture.refused(HUNK, body, StatusCode::CONFLICT, STALE_HUNK);
}

/// A revert over a file another save or program holds locked answers 503, to retry, where a
/// diff that changed is a conflict.
#[cfg(unix)]
#[test]
fn a_revert_over_a_file_another_program_holds_is_one_to_retry() {
    let fixture = changed(false);
    let body = request(&fixture, WORKING, REVERT, None, 1);
    let held = fs::File::open(fixture.root.path().join(FILE)).unwrap();
    held.lock().unwrap();

    let reply = fixture.post(HUNK, body);

    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    assert_eq!(fixture.read_file(), TWO_CHANGES);
}

#[test_case(|body| body["target"] = json!(STAGED), StatusCode::BAD_REQUEST, HUNK_TARGET ; "stage from the staged diff")]
#[test_case(|body| body["action"] = json!(UNSTAGE), StatusCode::BAD_REQUEST, HUNK_TARGET ; "unstage from the working diff")]
#[test_case(|body| body["path"] = json!(""), StatusCode::BAD_REQUEST, PATHS_REQUIRED ; "no path")]
#[test_case(|body| body["before"] = json!([40, 1]), StatusCode::BAD_REQUEST, HUNK_OUTSIDE ; "lines past the end")]
#[test_case(|body| {
    let empty = content_hash(b"");
    body["path"] = json!(NOWHERE);
    body["old_hash"] = json!(empty);
    body["new_hash"] = json!(empty);
}, StatusCode::NOT_FOUND, NO_HUNK_SIDE ; "a file on neither side")]
fn an_invalid_hunk_is_refused(change: fn(&mut Value), status: StatusCode, message: &str) {
    let fixture = changed(false);
    let mut body = request(&fixture, WORKING, STAGE, None, 0);
    change(&mut body);

    fixture.refused(HUNK, body, status, message);
}
