use std::hint;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use caudra_files::scm::repo::LINE_CUT;
use caudra_storage::sessions::{Session, SessionDatabase, SessionLease};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::super::OVERVIEW_PATH;
use super::super::overview::{MAX_ITEMS, ONE_SCOPE, OVERVIEW_RANGE};
use super::{
    FEATURE, Fixture, GIT_DIR, INITIAL, MAIN, MODEL, NO_CONFIG, ORIGIN_CWD, Reply,
    TranscriptMessage, git, spool_made,
};
use crate::projects::{PROJECTS_PATH, ProjectError};
use crate::test_server::self_path;

const LINKED: &str = "linked";
const MAIN_WORK: &str = "Tidy the main branch";
const FEATURE_WORK: &str = "Build the feature";
const MAIN_TIME: i64 = 4_000_000_000;
const FEATURE_TIME: i64 = MAIN_TIME + 100;
const OTHER_WORK: &str = "Start the other project";
const DEFAULT_ITEMS: usize = 8;
const EXTRA_ITEMS: usize = 9;
const OPEN_CARD: &str = "Retry the flaky upload";
const LINKED_CARD: &str = "Write the release notes";
const ARCHIVED_CARD: &str = "Drop the old exporter";
const DONE_CARD: &str = "Ship the importer";
const EDITED_CARD: &str = "Retry uploads with backoff";
const BACKLOG: &str = "Backlog";
const TODO: &str = "Todo";
const DONE: &str = "Done";
const UNKNOWN: &str = "AAAAAAAAAAAAAAAAAAAAAA";
/// Far longer than a line the overview carries.
const LONG_LINE: usize = 64 * 1024;

fn overview(fixture: &Fixture, query: &str) -> Reply {
    let path = format!("{}?{query}", self_path(OVERVIEW_PATH));
    fixture.server.send(Method::GET, &path, |request| {
        request.bearer_auth(&fixture.token)
    })
}

fn overview_json(fixture: &Fixture, query: &str) -> Value {
    let reply = overview(fixture, query);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

fn projects(fixture: &Fixture) -> Value {
    let reply = fixture
        .server
        .send(Method::GET, &self_path(PROJECTS_PATH), |request| {
            request.bearer_auth(&fixture.token)
        });
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

/// Adds the project at `root` and answers its id.
fn add_project(fixture: &Fixture, root: &Path) -> String {
    let reply = fixture
        .server
        .send(Method::POST, &self_path(PROJECTS_PATH), |request| {
            request
                .bearer_auth(&fixture.token)
                .json(&json!({"path": root}))
        });
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    serde_json::from_str::<Value>(&reply.body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The id of the listed checkout on `branch`.
fn worktree_on(fixture: &Fixture, branch: &str) -> String {
    projects(fixture)
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|project| project["worktrees"].as_array().unwrap())
        .find(|worktree| worktree["branch"] == branch)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn project_of(fixture: &Fixture, worktree: &str) -> String {
    projects(fixture)
        .as_array()
        .unwrap()
        .iter()
        .find(|project| {
            project["worktrees"]
                .as_array()
                .is_some_and(|worktrees| worktrees.iter().any(|listed| listed["id"] == worktree))
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Commits nothing at `time`, in Unix seconds, and answers the commit.
fn commit_at(root: &Path, message: &str, time: i64) -> String {
    let date = format!("@{time} +0000");
    let output = Command::new("git")
        .current_dir(root)
        .args(["commit", "-q", "--allow-empty", "-m", message])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NO_CONFIG)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(root, &["rev-parse", "HEAD"]).trim().to_owned()
}

fn summaries(reply: &Value) -> Vec<(&str, &str)> {
    reply["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| {
            (
                commit["worktree"].as_str().unwrap(),
                commit["summary"].as_str().unwrap(),
            )
        })
        .collect()
}

fn card_titles(reply: &Value) -> Vec<&str> {
    reply["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card["title"].as_str().unwrap())
        .collect()
}

fn find<'a>(board: &'a Value, list: &str, field: &str, value: &str) -> &'a Value {
    board[list]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item[field] == value)
        .unwrap()
}

/// Spins past the current millisecond, so the next board change is stamped
/// later than every one before.
fn next_millisecond() {
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };
    let start = now();
    while now() == start {
        hint::spin_loop();
    }
}

fn saved_session(fixture: &Fixture) -> Session<TranscriptMessage, Value, Value> {
    let session = Session::new(MODEL, ORIGIN_CWD);
    SessionDatabase::open_state(&fixture.server.state_dir)
        .unwrap()
        .save(&session, None)
        .unwrap();
    session
}

#[test_case("", 3 ; "all_of_them")]
#[test_case("commits=2", 2 ; "the_newest_asked_for")]
fn commits_merge_across_checkouts_once_each_newest_first(query: &str, listed: usize) {
    let fixture = Fixture::new();
    let initial = fixture.head();
    let place = TempDir::new().unwrap();
    let linked = place.path().join(LINKED);
    git(
        fixture.root.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            FEATURE,
            linked.to_str().unwrap(),
        ],
    );
    let main_commit = commit_at(fixture.root.path(), MAIN_WORK, MAIN_TIME);
    commit_at(&linked, FEATURE_WORK, FEATURE_TIME);
    let session = spool_made(&fixture, &main_commit);
    let feature = worktree_on(&fixture, FEATURE);

    let reply = overview_json(&fixture, query);

    let expected = [
        (feature.as_str(), FEATURE_WORK),
        (fixture.id.as_str(), MAIN_WORK),
        (fixture.id.as_str(), INITIAL),
    ];
    assert_eq!(summaries(&reply), expected[..listed]);
    let commits = reply["commits"].as_array().unwrap();
    assert_eq!(commits[0]["branch"], FEATURE);
    assert_eq!(commits[0]["time"], FEATURE_TIME);
    assert_eq!(commits[0]["origin"], Value::Null);
    assert_eq!(commits[1]["branch"], MAIN);
    assert_eq!(commits[1]["id"], main_commit);
    assert_eq!(
        commits[1]["origin"],
        json!({"session": session.id, "title": session.title, "cwd": ORIGIN_CWD})
    );
    assert!(commits.get(2).is_none_or(|commit| commit["id"] == initial));
    let project = project_of(&fixture, &fixture.id);
    assert!(commits.iter().all(|commit| commit["project"] == project));
}

#[test]
fn cards_leave_out_archived_and_done_and_come_latest_update_first() {
    let fixture = Fixture::new();
    let board = fixture.json("board");
    let [backlog, todo, done] =
        [BACKLOG, TODO, DONE].map(|name| find(&board, "lanes", "name", name)["id"].clone());
    let mut board = Value::Null;
    for title in [OPEN_CARD, ARCHIVED_CARD, DONE_CARD, LINKED_CARD] {
        next_millisecond();
        board = fixture.ok("board/card/create", json!({"title": title, "lane": todo}));
    }
    let card = |title| find(&board, "cards", "title", title).clone();
    let [open, archived, finished, linked] =
        [OPEN_CARD, ARCHIVED_CARD, DONE_CARD, LINKED_CARD].map(card);
    let archive =
        json!({"card": archived["id"], "revision": archived["revision"], "archived": true});
    fixture.ok("board/card/update", archive);
    let finish = json!({"card": finished["id"], "revision": finished["revision"], "lane": done});
    fixture.ok("board/card/update", finish);
    let [shown, hidden] = [saved_session(&fixture), saved_session(&fixture)];
    for session in [&shown, &hidden] {
        fixture.ok(
            "board/card/link",
            json!({"card": linked["id"], "session": session.id}),
        );
    }
    let _private =
        SessionLease::acquire_private(&fixture.server.state_dir, hidden.id, true).unwrap();
    next_millisecond();
    let edit = json!({
        "card": open["id"],
        "revision": open["revision"],
        "title": EDITED_CARD,
        "lane": backlog,
    });
    fixture.ok("board/card/update", edit);

    let reply = overview_json(&fixture, "");

    assert_eq!(card_titles(&reply), [EDITED_CARD, LINKED_CARD]);
    let cards = reply["cards"].as_array().unwrap();
    let common = fixture.root.path().join(GIT_DIR).canonicalize().unwrap();
    assert_eq!(cards[0]["lane"], backlog);
    assert_eq!(cards[0]["lane_name"], BACKLOG);
    assert_eq!(cards[0]["card"], open["id"]);
    assert_eq!(cards[0]["repository"], common.to_str().unwrap());
    assert_eq!(cards[0]["worktree"], fixture.id);
    assert!(cards[0]["updated"].as_u64() > cards[1]["updated"].as_u64());
    assert_eq!(cards[1]["sessions"], json!([shown.id]));
}

#[test_case("project"; "project")]
#[test_case("worktree"; "worktree")]
fn a_scope_keeps_only_its_checkouts(key: &str) {
    let fixture = Fixture::new();
    let other = TempDir::new().unwrap();
    git(other.path(), &["init", "-q", "-b", FEATURE]);
    for (name, value) in [
        ("user.name", "Other"),
        ("user.email", "other@example.invalid"),
    ] {
        git(other.path(), &["config", name, value]);
    }
    commit_at(other.path(), OTHER_WORK, MAIN_TIME);
    let other_project = add_project(&fixture, other.path());
    let other_worktree = worktree_on(&fixture, FEATURE);
    let scoped = if key == "project" {
        &other_project
    } else {
        &other_worktree
    };

    let everything = overview_json(&fixture, "");
    let reply = overview_json(&fixture, &format!("{key}={scoped}"));

    assert_eq!(everything["commits"].as_array().unwrap().len(), 2);
    assert_eq!(summaries(&reply), [(other_worktree.as_str(), OTHER_WORK)]);
    assert_eq!(reply["commits"][0]["project"], other_project);
}

#[test]
fn a_project_outside_git_is_left_out() {
    let fixture = Fixture::new();
    let plain = TempDir::new().unwrap();
    let project = add_project(&fixture, plain.path());

    let everything = overview_json(&fixture, "");
    let scoped = overview_json(&fixture, &format!("project={project}"));

    assert_eq!(summaries(&everything), [(fixture.id.as_str(), INITIAL)]);
    assert_eq!(scoped, json!({"commits": [], "cards": []}));
}

#[test_case("", DEFAULT_ITEMS, DEFAULT_ITEMS; "defaults")]
#[test_case("commits=3&cards=2", 3, 2; "asked")]
#[test_case("commits=50&cards=50", EXTRA_ITEMS + 1, EXTRA_ITEMS; "more_than_there_are")]
fn limits_cap_each_list(query: &str, commits: usize, cards: usize) {
    let fixture = Fixture::new();
    for index in 0..EXTRA_ITEMS {
        let time = MAIN_TIME + i64::try_from(index).unwrap();
        commit_at(fixture.root.path(), &index.to_string(), time);
        fixture.ok("board/card/create", json!({"title": index.to_string()}));
    }

    let reply = overview_json(&fixture, query);

    assert_eq!(reply["commits"].as_array().unwrap().len(), commits);
    assert_eq!(reply["cards"].as_array().unwrap().len(), cards);
}

/// A commit whose summary and author are longer than a line the overview carries is listed with
/// both cut.
#[test]
fn a_long_summary_and_author_are_cut() {
    let fixture = Fixture::new();
    let long = "s".repeat(LONG_LINE);
    git(fixture.root.path(), &["config", "user.name", &long]);
    commit_at(fixture.root.path(), &long, MAIN_TIME);

    let reply = overview_json(&fixture, "");

    for field in ["summary", "author"] {
        let shown = reply["commits"][0][field].as_str().unwrap();
        assert!(shown.len() < LONG_LINE, "{field}: {}", shown.len());
        assert!(shown.ends_with(LINE_CUT), "{field}: {shown}");
    }
}

#[test_case("commits=0".to_owned(), StatusCode::BAD_REQUEST, OVERVIEW_RANGE.to_owned(); "no_commits")]
#[test_case(format!("cards={}", MAX_ITEMS + 1), StatusCode::BAD_REQUEST, OVERVIEW_RANGE.to_owned(); "too_many_cards")]
#[test_case(format!("commits={}", MAX_ITEMS + 1), StatusCode::BAD_REQUEST, OVERVIEW_RANGE.to_owned(); "too_many_commits")]
#[test_case(format!("project={UNKNOWN}&worktree={UNKNOWN}"), StatusCode::BAD_REQUEST, ONE_SCOPE.to_owned(); "both_scopes")]
#[test_case(format!("project={UNKNOWN}"), StatusCode::NOT_FOUND, ProjectError::UnknownProject(UNKNOWN.to_owned()).message(); "unknown_project")]
#[test_case(format!("worktree={UNKNOWN}"), StatusCode::NOT_FOUND, ProjectError::UnknownWorktree(UNKNOWN.to_owned()).message(); "unknown_worktree")]
fn bad_requests_are_refused(query: String, status: StatusCode, message: String) {
    let fixture = Fixture::new();

    let reply = overview(&fixture, &query);

    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap()["error"],
        message
    );
}
