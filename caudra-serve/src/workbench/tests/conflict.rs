use std::fs;
use std::path::Path;
use std::process::Command;

use caudra_files::scm::repo::STALE_CONFLICT;
use http::StatusCode;
use serde_json::{Value, json};
use test_case::test_case;

use super::super::conflict::{NOT_CONFLICTED, ONE_RESOLUTION};
use super::{FEATURE, FILE, Fixture, MAIN, MERGE_DID_NOT_CONFLICT, NO_CONFIG, git};
use crate::test_server::Reply;

const BASE_TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";
const CURRENT_TEXT: &str = "one\ncurrent\nthree\nfour\nfive\nSIX\nseven\n";
const INCOMING_TEXT: &str = "one\nincoming\nthree\nFOUR\nfive\nsix\nseven\n";
const AUTO_TEXT: &str = "one\ntwo\nthree\nFOUR\nfive\nSIX\nseven\n";
const RESOLVED_TEXT: &str = "one\nresolved\nthree\nFOUR\nfive\nSIX\nseven\n";
const BASE_BYTES: &[u8] = b"\0base";
const CURRENT_BYTES: &[u8] = b"\0current";
const INCOMING_BYTES: &[u8] = b"\0incoming";
const CONFLICT: &str = "git/conflict?path=hello.txt";

#[derive(Clone, Copy)]
enum Operation {
    Merge,
    Rebase,
    CherryPick,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Text,
    DeleteModify,
    Binary,
}

fn write(root: &Path, edit: Edit, bytes: &[u8], text: &str) {
    match edit {
        Edit::Binary => fs::write(root.join(FILE), bytes).unwrap(),
        Edit::Text | Edit::DeleteModify => fs::write(root.join(FILE), text).unwrap(),
    }
}

/// `main` and `feature` both changed [`FILE`] since the commit they share, and
/// `operation` stopped on it with `main`'s side current.
fn conflicted(operation: Operation, edit: Edit) -> Fixture {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    write(root, edit, BASE_BYTES, BASE_TEXT);
    git(root, &["commit", "-qam", "base"]);
    git(root, &["switch", "-qc", FEATURE]);
    write(root, edit, INCOMING_BYTES, INCOMING_TEXT);
    git(root, &["commit", "-qam", "incoming"]);
    git(root, &["switch", "-q", MAIN]);
    match edit {
        Edit::DeleteModify => {
            git(root, &["rm", "-q", FILE]);
        }
        _ => write(root, edit, CURRENT_BYTES, CURRENT_TEXT),
    }
    git(root, &["commit", "-qam", "current"]);
    let args: &[&str] = match operation {
        Operation::Merge => &["merge", "-q", FEATURE],
        Operation::CherryPick => &["cherry-pick", FEATURE],
        Operation::Rebase => {
            git(root, &["switch", "-q", FEATURE]);
            &["rebase", "-q", MAIN]
        }
    };
    let stopped = Command::new("git")
        .current_dir(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NO_CONFIG)
        .output()
        .unwrap();
    assert!(!stopped.status.success(), "{MERGE_DID_NOT_CONFLICT}");
    fixture
}

/// A region one line long at `line` of every text.
fn region(kind: &str, line: usize) -> Value {
    let lines = [line, line + 1];
    json!({"kind": kind, "base": lines, "ours": lines, "theirs": lines, "result": lines})
}

fn resolve(fixture: &Fixture, conflict: &Value, resolution: Value) -> Reply {
    let mut body = json!({
        "path": FILE,
        "expected": {"stage_ids": conflict["stage_ids"], "result_hash": conflict["result_hash"]},
        "stage": true,
    });
    body.as_object_mut()
        .unwrap()
        .extend(resolution.as_object().unwrap().clone());
    fixture.post("git/resolve", body)
}

#[test_case(Operation::Merge ; "merge")]
#[test_case(Operation::Rebase ; "rebase")]
#[test_case(Operation::CherryPick ; "cherry_pick")]
fn a_text_conflict_merges_its_sides_and_resolves(operation: Operation) {
    let fixture = conflicted(operation, Edit::Text);
    let conflict = fixture.json(CONFLICT);

    assert_eq!(conflict["kind"], "text");
    assert_eq!(
        (
            &conflict["labels"]["current"],
            &conflict["labels"]["incoming"]
        ),
        (&json!(MAIN), &json!(FEATURE))
    );
    assert_eq!(
        [
            &conflict["base"],
            &conflict["current"],
            &conflict["incoming"]
        ],
        [BASE_TEXT, CURRENT_TEXT, INCOMING_TEXT]
            .map(|text| json!(text))
            .each_ref()
    );
    assert_eq!(conflict["auto_result"], AUTO_TEXT);
    assert_eq!(
        conflict["regions"],
        json!([
            region("unchanged", 0),
            region("conflict", 1),
            region("unchanged", 2),
            region("theirs", 3),
            region("unchanged", 4),
            region("ours", 5),
            region("unchanged", 6),
        ])
    );
    assert!(
        conflict["result"].as_str().unwrap().contains("<<<<<<<"),
        "{conflict}"
    );

    let resolved = resolve(&fixture, &conflict, json!({"contents": RESOLVED_TEXT}));
    assert_eq!(resolved.status, StatusCode::NO_CONTENT, "{}", resolved.body);
    assert_eq!(fixture.read_file(), RESOLVED_TEXT);
    assert_eq!(fixture.json("git/status")["conflicts"], json!([]));
    let gone = fixture.get(CONFLICT);
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
    assert!(gone.body.contains(NOT_CONFLICTED), "{}", gone.body);
}

#[test_case(Edit::DeleteModify, "deleted_by_us", "incoming", Some(INCOMING_TEXT.as_bytes()) ; "delete_modify")]
#[test_case(Edit::Binary, "binary", "current", Some(CURRENT_BYTES) ; "binary")]
#[test_case(Edit::Binary, "binary", "delete", None ; "binary_deleted")]
fn a_conflict_that_is_not_text_resolves_by_choice(
    edit: Edit,
    kind: &str,
    choice: &str,
    result: Option<&[u8]>,
) {
    let fixture = conflicted(Operation::Merge, edit);
    let conflict = fixture.json(CONFLICT);

    assert_eq!(conflict["kind"], kind);
    assert_eq!(conflict["regions"], json!([]));
    assert_eq!(conflict["auto_result"], Value::Null);
    if edit == Edit::Binary {
        assert_eq!(conflict["result"], Value::Null);
    }

    let resolved = resolve(&fixture, &conflict, json!({"choice": choice}));
    assert_eq!(resolved.status, StatusCode::NO_CONTENT, "{}", resolved.body);
    assert_eq!(
        fs::read(fixture.root.path().join(FILE)).ok().as_deref(),
        result
    );
    assert_eq!(fixture.json("git/status")["conflicts"], json!([]));
}

#[test]
fn a_resolution_of_a_changed_file_is_refused_as_stale() {
    let fixture = conflicted(Operation::Merge, Edit::Text);
    let conflict = fixture.json(CONFLICT);
    fs::write(fixture.root.path().join(FILE), RESOLVED_TEXT).unwrap();

    let refused = resolve(&fixture, &conflict, json!({"choice": "current"}));
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert!(refused.body.contains(STALE_CONFLICT), "{}", refused.body);
    assert_eq!(fixture.json("git/status")["conflicts"][0]["path"], FILE);
}

#[test_case(json!({"contents": RESOLVED_TEXT, "choice": "current"}) ; "both")]
#[test_case(json!({}) ; "neither")]
fn a_resolution_is_contents_or_a_choice(resolution: Value) {
    let fixture = conflicted(Operation::Merge, Edit::Text);
    let conflict = fixture.json(CONFLICT);

    let refused = resolve(&fixture, &conflict, resolution);
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert!(refused.body.contains(ONE_RESOLUTION), "{}", refused.body);
}
