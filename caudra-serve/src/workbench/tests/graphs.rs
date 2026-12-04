use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;

use http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::super::files::hash;
use super::super::graphs::{
    GRAPHS_OFF, GRAPHS_OFF_REASON, KEPT_REVISIONS, NOT_A_GRAPH, NOT_AT_REVISION, WORKING_TREE, keep,
};
use super::{FILE, Fixture, UPDATE_FIXTURES, git};

const GRAPH_FILE: &str = "people.cgraph";
const GRAPH: &str = r#"{"cgraph":0,"id":"people"}
{"kind":"type","id":"t:local/Person","label":"Person","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"type","id":"t:local/Company","label":"Company","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"link_type","id":"lt:local/works_at","label":"works at","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"source","id":"s_web","title":"Team page","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_acme","label":"Acme","types":["t:local/Company"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_ada","label":"Ada","types":["t:local/Person"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_cy","label":"Cy","types":["t:local/Person"],"recorded_at":"2025-06-01T00:00:00Z","recorded_by":"user"}
{"kind":"link","id":"l_ada_acme","from":"o_ada","to":"o_acme","type":"lt:local/works_at","evidence":[{"source":"s_web","selector":{"exact":"Ada works at Acme"}}],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"prop","id":"p:local/role","datatype":"string","label":"role","recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"claim","id":"c_role","subject":"o_ada","predicate":"p:local/role","value":"engineer","source":"s_web","selector":{"exact":"Ada is an engineer"},"recorded_at":"2025-02-01T00:00:00Z","recorded_by":"user","batch":"b_import"}
{"kind":"note","id":"n_ada","author":"user","body":"Checked with Ada.","targets":["o_ada"],"recorded_at":"2025-02-01T00:00:01Z","recorded_by":"user","batch":"b_import"}
"#;
/// A person an agent proposed, waiting for review.
const PROPOSED: &str = r#"{"kind":"object","id":"o_dee","label":"Dee","types":["t:local/Person"],"status":"proposed","recorded_at":"2025-07-01T00:00:00Z","recorded_by":"agent:caudra","batch":"b_agent"}
"#;
const DEE: &str = "o_dee";
const QUEUE: &str = "graph/queue";
const REVIEW: &str = "graph/review";
const CY: &str = r#""label":"Cy""#;
const CYRUS: &str = r#""label":"Cyrus""#;
const ADA: &str = "o_ada";
const CY_ID: &str = "o_cy";
const ADA_AT_ACME: &str = "l_ada_acme";
const EARLY: &str = "2025-03-01";
const REVISIONS: &str = "graph/revisions?path=people.cgraph";
const OUTLINE: &str = "graph/outline";
const GRAPH_FIXTURE: &str = "web/client/src/graph/fixtures/golden.json";
/// What the fixture writes for the commits that wrote the graph, newest first, and the one before.
const FIXED_COMMITS: [&str; 2] = [
    "2222222222222222222222222222222222222222",
    "1111111111111111111111111111111111111111",
];
const FIXED_INITIAL: &str = "3333333333333333333333333333333333333333";
const FIXED_TIME: i64 = 1_767_225_600;
/// What the fixture writes for the review record a review wrote, and the version it left.
const FIXED_REVIEW: &str = "r_fixed";
const FIXED_REVIEWED: &str = "4444444444444444444444444444444444444444444444444444444444444444";

fn graphs_on() -> Fixture {
    Fixture::configured(|projects| projects.with_graphs(true))
}

/// A fixture with the experiment on and [`GRAPH`] in the worktree, uncommitted.
fn with_graph() -> Fixture {
    let fixture = graphs_on();
    fs::write(fixture.root.path().join(GRAPH_FILE), GRAPH).unwrap();
    fixture
}

/// A fixture with the experiment on and [`GRAPH`] with [`PROPOSED`] in the worktree, answering
/// that version's SHA-256.
fn with_proposal() -> (Fixture, String) {
    let fixture = graphs_on();
    let graph = format!("{GRAPH}{PROPOSED}");
    fs::write(fixture.root.path().join(GRAPH_FILE), &graph).unwrap();
    (fixture, hash(graph.as_bytes()))
}

/// Commits the graph as it is in the worktree and answers the commit.
fn commit_graph(fixture: &Fixture, message: &str) -> String {
    git(fixture.root.path(), &["add", GRAPH_FILE]);
    git(fixture.root.path(), &["commit", "-qm", message]);
    fixture.head()
}

fn rename_cy(fixture: &Fixture) -> String {
    let renamed = GRAPH.replace(CY, CYRUS);
    fs::write(fixture.root.path().join(GRAPH_FILE), &renamed).unwrap();
    renamed
}

fn ids(items: &Value, key: &str) -> Vec<String> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.pointer(key).unwrap().as_str().unwrap().to_owned())
        .collect()
}

#[test_case(OUTLINE ; "outline")]
#[test_case("graph/rows" ; "rows")]
#[test_case("graph/search" ; "search")]
#[test_case("graph/evidence" ; "evidence")]
#[test_case("graph/attachment" ; "attachment")]
#[test_case("graph/diff" ; "diff")]
#[test_case(QUEUE ; "queue")]
fn graph_reads_are_refused_while_the_experiment_is_off(route: &str) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(GRAPH_FILE), GRAPH).unwrap();

    let reply = fixture.post(
        route,
        json!({"path": GRAPH_FILE, "ids": [ADA], "text": "ada"}),
    );

    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    let refusal: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(refusal["error"], GRAPHS_OFF);
    assert_eq!(refusal["reason"], GRAPHS_OFF_REASON);
}

#[test]
fn a_review_is_refused_while_the_experiment_is_off() {
    let fixture = Fixture::new();
    let graph = format!("{GRAPH}{PROPOSED}");
    fs::write(fixture.root.path().join(GRAPH_FILE), &graph).unwrap();
    let decisions = json!([{"target": DEE, "verdict": "accept"}]);

    let reply = fixture.post(
        REVIEW,
        json!({"path": GRAPH_FILE, "base": hash(graph.as_bytes()), "decisions": decisions}),
    );

    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert!(reply.body.contains(GRAPHS_OFF), "{}", reply.body);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(GRAPH_FILE)).unwrap(),
        graph
    );
}

#[test]
fn an_accepted_entry_leaves_the_queue() {
    let (fixture, base) = with_proposal();
    let accept = json!([{"target": DEE, "verdict": "accept", "reason": "On the team page"}]);

    let before = fixture.ok(QUEUE, json!({"path": GRAPH_FILE}));
    let reviewed = fixture.ok(
        REVIEW,
        json!({"path": GRAPH_FILE, "base": base, "decisions": accept}),
    );
    let after = fixture.ok(QUEUE, json!({"path": GRAPH_FILE}));

    assert_eq!(ids(&before["page"]["items"], "/target"), [DEE]);
    assert_eq!(before["counts"]["objects"], 1);
    assert_eq!(reviewed["written"].as_array().map(Vec::len), Some(1));
    assert_eq!(after["page"]["total"], 0);
}

#[test]
fn a_review_against_a_stale_version_writes_nothing() {
    let (fixture, base) = with_proposal();
    let accept = json!([{"target": DEE, "verdict": "accept"}]);
    fixture.ok(
        REVIEW,
        json!({"path": GRAPH_FILE, "base": base, "decisions": accept}),
    );
    let written = fs::read_to_string(fixture.root.path().join(GRAPH_FILE)).unwrap();

    let reply = fixture.post(
        REVIEW,
        json!({"path": GRAPH_FILE, "base": base, "decisions": [{"target": DEE, "verdict": "reject"}]}),
    );

    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(GRAPH_FILE)).unwrap(),
        written
    );
}

#[test]
fn revisions_are_refused_while_the_experiment_is_off() {
    let fixture = Fixture::new();

    let reply = fixture.get(REVISIONS);

    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert!(reply.body.contains(GRAPHS_OFF), "{}", reply.body);
}

#[test]
fn only_cgraph_files_open() {
    let fixture = with_graph();

    fixture.refused(
        OUTLINE,
        json!({"path": FILE}),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        NOT_A_GRAPH,
    );
}

#[test]
fn a_graph_outside_the_worktree_is_refused() {
    let fixture = with_graph();

    let reply = fixture.post(OUTLINE, json!({"path": "../people.cgraph"}));

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_worktree_is_refused() {
    let fixture = with_graph();
    let outside = TempDir::new().unwrap();
    let target = outside.path().join(GRAPH_FILE);
    fs::write(&target, GRAPH).unwrap();
    symlink(&target, fixture.root.path().join("linked.cgraph")).unwrap();

    let reply = fixture.post(OUTLINE, json!({"path": "linked.cgraph"}));

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
}

#[test]
fn the_outline_rows_and_search_read_through_the_engine() {
    let fixture = with_graph();

    let outline = fixture.ok(OUTLINE, json!({"path": GRAPH_FILE}));
    let rows = fixture.ok(
        "graph/rows",
        json!({"path": GRAPH_FILE, "types": ["t:local/Person"], "view": {"known_at": EARLY}}),
    );
    let hits = fixture.ok("graph/search", json!({"path": GRAPH_FILE, "text": "cy"}));

    assert_eq!(
        (outline["objects"].clone(), outline["links"].clone()),
        (json!(3), json!(1))
    );
    assert_eq!(ids(&rows["page"]["items"], "/record/id"), [ADA]);
    assert_eq!(rows["page"]["total"], 1);
    assert_eq!(ids(&hits["items"], "/node/id"), [CY_ID]);
}

#[test]
fn focus_and_evidence_answer_for_one_object() {
    let fixture = with_graph();

    let focus = fixture.ok("graph/focus", json!({"path": GRAPH_FILE, "roots": [ADA]}));
    let evidence = fixture.ok(
        "graph/evidence",
        json!({"path": GRAPH_FILE, "ids": [ADA_AT_ACME]}),
    );

    assert_eq!(
        ids(&focus["groups"]["items"], "/links/0/link"),
        [ADA_AT_ACME]
    );
    assert_eq!(ids(&evidence["items"], "/source/id"), ["s_web"]);
}

#[test]
fn a_bad_view_is_refused_in_the_engines_words() {
    let fixture = with_graph();

    let reply = fixture.post(
        OUTLINE,
        json!({"path": GRAPH_FILE, "view": {"valid_at": "soon"}}),
    );

    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert!(reply.body.contains("soon"), "{}", reply.body);
}

#[test]
fn revisions_list_each_commit_that_wrote_the_graph_and_the_worktree_version() {
    let fixture = with_graph();
    let first = commit_graph(&fixture, "add the graph");
    let second_bytes = rename_cy(&fixture);
    let second = commit_graph(&fixture, "rename Cy");
    fs::write(fixture.root.path().join(GRAPH_FILE), GRAPH).unwrap();

    let reply = fixture.json(REVISIONS);

    assert_eq!(reply["working"]["sha256"], hash(GRAPH.as_bytes()));
    assert_eq!(ids(&reply["revisions"], "/commit/id"), [second, first]);
    let hashes: Vec<&str> = reply["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|revision| revision["sha256"].as_str().unwrap())
        .collect();
    assert_eq!(
        hashes,
        [hash(second_bytes.as_bytes()), hash(GRAPH.as_bytes())]
    );
    assert_eq!(reply["next"], Value::Null);
}

#[test]
fn a_read_at_a_revision_sees_that_commits_graph() {
    let fixture = with_graph();
    let first = commit_graph(&fixture, "add the graph");
    rename_cy(&fixture);

    let then = fixture.ok(
        "graph/search",
        json!({"path": GRAPH_FILE, "revision": first, "text": "cyrus"}),
    );
    let now = fixture.ok("graph/search", json!({"path": GRAPH_FILE, "text": "cyrus"}));

    assert_eq!(then["total"], 0);
    assert_eq!(ids(&now["items"], "/node/id"), [CY_ID]);
}

#[test]
fn a_revision_without_the_graph_is_not_found() {
    let fixture = with_graph();
    let initial = fixture.head();

    fixture.refused(
        OUTLINE,
        json!({"path": GRAPH_FILE, "revision": initial}),
        StatusCode::NOT_FOUND,
        NOT_AT_REVISION,
    );
}

#[test]
fn a_diff_from_a_commit_to_the_worktree_labels_each_side() {
    let fixture = with_graph();
    let first = commit_graph(&fixture, "add the graph");
    let renamed = rename_cy(&fixture);

    let changes = fixture.ok("graph/diff", json!({"path": GRAPH_FILE, "old": first}));

    assert_eq!(changes["old"], hash(GRAPH.as_bytes()));
    assert_eq!(changes["new"], hash(renamed.as_bytes()));
    assert_eq!(changes["changed"], 1);
    let change = &changes["records"]["items"][0];
    assert_eq!(change["id"], CY_ID);
    assert_eq!(
        (
            change["old"]["label"].clone(),
            change["new"]["label"].clone()
        ),
        (json!("Cy"), json!("Cyrus"))
    );
}

#[test]
fn an_attachment_names_the_worktree_and_quotes_the_selection() {
    let fixture = with_graph();

    let attached = fixture.ok(
        "graph/attachment",
        json!({"path": GRAPH_FILE, "ids": [ADA, "o_nobody"]}),
    );

    let resource = &attached["resource"];
    assert_eq!(resource["revision"], WORKING_TREE);
    assert_eq!(resource["sha256"], hash(GRAPH.as_bytes()));
    assert_eq!(resource["objects"], json!([ADA]));
    assert_eq!(resource["missing"], json!(["o_nobody"]));
    let text = attached["text"].as_str().unwrap();
    assert!(text.contains(r#"object "o_ada" "Ada""#), "{text}");
}

/// Every graph route's reply as the web's client parses it, with what changes from run to run
/// (commit ids and times) written as fixed values.
#[test]
fn graph_replies_match_the_web_fixture() {
    let fixture = with_graph();
    let first = commit_graph(&fixture, "add the graph");
    rename_cy(&fixture);
    let second = commit_graph(&fixture, "rename Cy");
    let target = |extra: Value| {
        let mut body = json!({"path": GRAPH_FILE});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };
    let mut revisions = fixture.json(REVISIONS);
    for (index, revision) in revisions["revisions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        let commit = &mut revision["commit"];
        commit["id"] = json!(FIXED_COMMITS[index]);
        commit["parents"] = json!(
            FIXED_COMMITS
                .get(index + 1)
                .map_or(vec![FIXED_INITIAL], |parent| vec![*parent])
        );
        commit["committed"] = json!(FIXED_TIME);
    }
    let off = Fixture::new().post(OUTLINE, json!({"path": GRAPH_FILE}));
    let (proposal, base) = with_proposal();
    let queue = proposal.ok(QUEUE, json!({"path": GRAPH_FILE}));
    let mut review = proposal.ok(
        REVIEW,
        json!({"path": GRAPH_FILE, "base": base, "decisions": [{"target": DEE, "verdict": "dispute"}]}),
    );
    review["written"] = json!([FIXED_REVIEW]);
    review["sha256"] = json!(FIXED_REVIEWED);
    let value = json!({
        "revisions": revisions,
        "outline": fixture.ok(OUTLINE, target(json!({}))),
        "rows": fixture.ok("graph/rows", target(json!({"kind": "links"}))),
        "objectRows": fixture.ok("graph/rows", target(json!({"view": {"known_at": EARLY}}))),
        "search": fixture.ok("graph/search", target(json!({"text": "ada"}))),
        "focus": fixture.ok("graph/focus", target(json!({"roots": [ADA], "hops": 2}))),
        "routes": fixture.ok("graph/routes", target(json!({"from": ADA, "to": "o_acme"}))),
        "records": fixture.ok("graph/records", target(json!({"ids": [ADA, "o_nobody"]}))),
        "facts": fixture.ok("graph/facts", target(json!({"id": ADA}))),
        "evidence": fixture.ok("graph/evidence", target(json!({"ids": [ADA_AT_ACME, ADA], "include_retired": true}))),
        "batches": fixture.ok("graph/batches", target(json!({}))),
        "attachment": fixture.ok("graph/attachment", target(json!({"revision": second, "ids": [ADA, ADA_AT_ACME]}))),
        "diff": fixture.ok("graph/diff", target(json!({"old": first, "new": second}))),
        "off": serde_json::from_str::<Value>(&off.body).unwrap(),
        "queue": queue,
        "review": review,
    })
    .to_string()
    .replace(&second, FIXED_COMMITS[0]);
    let value: Value = serde_json::from_str(&value).unwrap();
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(GRAPH_FIXTURE);
    if env::var_os(UPDATE_FIXTURES).is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}

#[test]
fn kept_revisions_stay_within_their_bound() {
    const FIRST: &[u8] = b"0";
    let dir = TempDir::new().unwrap();
    for version in 0..KEPT_REVISIONS + 3 {
        keep(dir.path(), version.to_string().as_bytes()).unwrap();
    }

    let again = keep(dir.path(), FIRST).unwrap();

    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), KEPT_REVISIONS);
    assert_eq!(fs::read(again).unwrap(), FIRST);
}
