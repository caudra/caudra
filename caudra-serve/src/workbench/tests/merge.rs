use std::fs;
use std::path::Path;

use caudra_diff::merge3;
use caudra_files::fs::confined::MAX_FILE_BYTES;
use caudra_files::scm::engine::ConflictRead;
use caudra_files::scm::ops::INVALID_ID;
use caudra_files::scm::repo::{
    ConflictKind, ConflictLabels, ConflictSides, ConflictStages, MergeConflict, MergeConflictKind,
    Mergeability,
};
use http::header::{ETAG, IF_NONE_MATCH};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::super::compare::Pending;
use super::super::conflict::{ConflictReply, PATH_REQUIRED};
use super::{CHANGED, FEATURE, FILE, Fixture, MAIN, NEW_FILE, ORIGINAL, SHORT_ID, TWO_LINES, git};

const MERGE_FIXTURE: &str = "web/src/workbench/fixtures/merge.json";
const ORPHAN: &str = "orphan";
const LARGE: &str = "large.txt";
const MISSING: &str = "missing.txt";
const MOVED: &str = "moved.txt";
const NO_SUCH_COMMIT: &str = "no commit is named";
const NO_SUCH_PATH: &str = "nothing is at";
const TOO_LARGE: &str = "8 MiB";
const NOT_REVALIDATED: &str = "a known mergeability must not be sent again";

/// Commits `text` as `path` on `branch`.
fn commit_on(fixture: &Fixture, branch: &str, path: &str, text: &str) {
    let root = fixture.root.path();
    git(root, &["switch", "-q", branch]);
    fs::write(root.join(path), text).unwrap();
    git(root, &["add", path]);
    git(root, &["commit", "-qm", branch]);
}

fn up_to_date(fixture: &Fixture) {
    commit_on(fixture, MAIN, FILE, CHANGED);
}

fn fast_forward(fixture: &Fixture) {
    commit_on(fixture, FEATURE, FILE, CHANGED);
}

fn clean(fixture: &Fixture) {
    commit_on(fixture, FEATURE, FILE, CHANGED);
    commit_on(fixture, MAIN, NEW_FILE, ORIGINAL);
}

fn conflicting(fixture: &Fixture) {
    commit_on(fixture, FEATURE, FILE, CHANGED);
    commit_on(fixture, MAIN, FILE, TWO_LINES);
}

fn unrelated(fixture: &Fixture) {
    let root = fixture.root.path();
    git(root, &["switch", "-q", "--orphan", ORPHAN]);
    fs::write(root.join(NEW_FILE), CHANGED).unwrap();
    git(root, &["add", NEW_FILE]);
    git(root, &["commit", "-qm", ORPHAN]);
    git(root, &["branch", "-f", FEATURE]);
}

fn too_large(fixture: &Fixture) {
    commit_on(
        fixture,
        FEATURE,
        LARGE,
        &"a".repeat(MAX_FILE_BYTES as usize + 1),
    );
}

/// `main` and `feature` at the fixture's first commit, then moved apart by
/// `build`, with `main` checked out. Returns `main`'s and `feature`'s tips.
fn branched(build: fn(&Fixture)) -> (Fixture, String, String) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    git(root, &["branch", FEATURE]);
    build(&fixture);
    git(root, &["switch", "-q", MAIN]);
    let (main, feature) = (tip(root, MAIN), tip(root, FEATURE));
    (fixture, main, feature)
}

fn tip(root: &Path, branch: &str) -> String {
    git(root, &["rev-parse", branch]).trim().to_owned()
}

#[test_case(up_to_date, json!({"state": "up_to_date"}) ; "up_to_date")]
#[test_case(fast_forward, json!({"state": "fast_forward"}) ; "fast_forward")]
#[test_case(clean, json!({"state": "clean"}) ; "clean")]
#[test_case(unrelated, json!({"state": "unrelated"}) ; "unrelated")]
#[test_case(conflicting, json!({"state": "conflicts", "files": [{"path": FILE, "kind": "content"}], "truncated": false}) ; "conflicts")]
fn mergeability_says_how_merging_head_into_base_goes(build: fn(&Fixture), expected: Value) {
    let (fixture, main, feature) = branched(build);

    let reply = fixture.json(&format!("git/mergeability?base={main}&head={feature}"));

    assert_eq!(reply, expected);
}

#[test_case((); "etag")]
fn a_known_mergeability_is_not_sent_again(_: ()) {
    let (fixture, main, feature) = branched(conflicting);
    let suffix = format!("git/mergeability?base={main}&head={feature}");

    let first = fixture.get(&suffix);
    let etag = first.headers[ETAG].clone();
    let repeated = fixture
        .server
        .send(Method::GET, &fixture.url(&suffix), |request| {
            request
                .bearer_auth(&fixture.token)
                .header(IF_NONE_MATCH, &etag)
        });

    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(
        repeated.status,
        StatusCode::NOT_MODIFIED,
        "{NOT_REVALIDATED}"
    );
    assert_eq!(repeated.headers[ETAG], etag, "{NOT_REVALIDATED}");
    assert!(repeated.body.is_empty(), "{NOT_REVALIDATED}");
}

#[test_case((); "content")]
fn a_conflict_preview_reads_like_a_conflict_with_nothing_behind_it(_: ()) {
    let (fixture, main, feature) = branched(conflicting);
    let merge_base = tip(fixture.root.path(), &format!("{MAIN}~1"));

    let reply = fixture.json(&format!(
        "git/compare/conflict?base={main}&head={feature}&path={FILE}&base_label={MAIN}&head_label={FEATURE}"
    ));

    assert_eq!(reply["kind"], "text");
    assert_eq!(
        reply["labels"],
        json!({"current": MAIN, "incoming": FEATURE, "base": &merge_base[..SHORT_ID]})
    );
    assert_eq!(
        [&reply["base"], &reply["current"], &reply["incoming"]],
        [ORIGINAL, TWO_LINES, CHANGED].map(Value::from).each_ref()
    );
    assert_eq!(reply["result"], reply["auto_result"]);
    assert_eq!(reply["result_hash"], Value::Null);
    assert_eq!(
        reply["stage_ids"],
        json!({"base": null, "current": null, "incoming": null})
    );
    assert!(!reply["regions"].as_array().unwrap().is_empty());
}

#[test_case("git/mergeability?base=main&head=main", StatusCode::BAD_REQUEST, INVALID_ID ; "mergeability_of_a_name")]
#[test_case("git/mergeability?base=abcdef0123&head=abcdef0123", StatusCode::NOT_FOUND, NO_SUCH_COMMIT ; "mergeability_of_an_unknown_commit")]
#[test_case("git/compare/conflict?base=main&head=main&path=hello.txt", StatusCode::BAD_REQUEST, INVALID_ID ; "preview_of_a_name")]
#[test_case("git/compare/conflict?base=abcdef0123&head=abcdef0123&path=hello.txt", StatusCode::NOT_FOUND, NO_SUCH_COMMIT ; "preview_of_an_unknown_commit")]
#[test_case("git/compare/conflict?base=abcdef0123&head=abcdef0123&path=", StatusCode::BAD_REQUEST, PATH_REQUIRED ; "preview_without_a_path")]
#[test_case("git/compare/conflict?base=abcdef0123&head=abcdef0123&path=../outside", StatusCode::FORBIDDEN, "" ; "preview_outside_the_tree")]
fn a_merge_that_cannot_be_read_is_refused(suffix: &str, status: StatusCode, message: &str) {
    let fixture = Fixture::new();

    let reply = fixture.get(suffix);

    assert_eq!(reply.status, status, "{}", reply.body);
    assert!(reply.body.contains(message), "{}", reply.body);
}

#[test_case(too_large, LARGE, StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE ; "past_the_size_limit")]
#[test_case(conflicting, MISSING, StatusCode::NOT_FOUND, NO_SUCH_PATH ; "on_no_side")]
fn a_conflict_preview_that_cannot_be_read_is_refused(
    build: fn(&Fixture),
    path: &str,
    status: StatusCode,
    message: &str,
) {
    let (fixture, main, feature) = branched(build);

    let reply = fixture.get(&format!(
        "git/compare/conflict?base={main}&head={feature}&path={path}"
    ));

    assert_eq!(reply.status, status, "{}", reply.body);
    assert!(reply.body.contains(message), "{}", reply.body);
}

#[test_case((); "merge_contract")]
fn write_and_check_merge_contract_fixture(_: ()) {
    let conflict = |path: &str, from: Option<&str>, kind| MergeConflict {
        path: path.to_owned(),
        from: from.map(str::to_owned),
        kind,
    };
    let sides = ConflictReply::new(ConflictRead {
        sides: ConflictSides {
            kind: ConflictKind::Text,
            base: Some(ORIGINAL.to_owned()),
            current: Some(TWO_LINES.to_owned()),
            incoming: Some(CHANGED.to_owned()),
            stages: ConflictStages::default(),
            labels: ConflictLabels {
                current: Some(MAIN.to_owned()),
                incoming: Some(FEATURE.to_owned()),
                base: Some("a".repeat(SHORT_ID)),
            },
        },
        merge: Some(merge3(ORIGINAL, TWO_LINES, CHANGED)),
    });
    let preview = ConflictReply {
        result: sides.auto_result.clone(),
        ..sides
    };
    let value = json!({
        "mergeability": {
            "checking": Pending::Checking,
            "up_to_date": Mergeability::UpToDate,
            "fast_forward": Mergeability::FastForward,
            "unrelated": Mergeability::Unrelated,
            "clean": Mergeability::Clean,
            "conflicts": Mergeability::Conflicts {
                files: vec![
                    conflict(FILE, None, MergeConflictKind::Content),
                    conflict(NEW_FILE, None, MergeConflictKind::AddAdd),
                    conflict(LARGE, None, MergeConflictKind::ModifyDelete),
                    conflict(MISSING, None, MergeConflictKind::DeleteModify),
                    conflict(MOVED, Some(FILE), MergeConflictKind::Rename),
                    conflict(ORPHAN, None, MergeConflictKind::Binary),
                    conflict(MAIN, None, MergeConflictKind::Type),
                ],
                truncated: true,
            },
        },
        "preview": preview,
    });
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(MERGE_FIXTURE);
    if std::env::var_os("UPDATE_WORKBENCH_FIXTURES").is_some() {
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}
