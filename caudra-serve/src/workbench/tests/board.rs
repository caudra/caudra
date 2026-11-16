use std::path::Path;

use caudra_storage::board::LinkKind;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{Session, SessionDatabase, SessionLease};
use http::StatusCode;
use serde_json::{Value, json};
use test_case::test_case;

use super::super::board::{BOTH_PLACES, NO_LANE_CHANGE};
use super::{Fixture, GIT_DIR, MODEL, ORIGIN_CWD, TranscriptMessage};

const BOARD: &str = "board";
const CREATE_LANE: &str = "board/lane/create";
const UPDATE_LANE: &str = "board/lane/update";
const MOVE_LANE: &str = "board/lane/move";
const DELETE_LANE: &str = "board/lane/delete";
const CREATE_CARD: &str = "board/card/create";
const UPDATE_CARD: &str = "board/card/update";
const MOVE_CARD: &str = "board/card/move";
const DELETE_CARD: &str = "board/card/delete";
const BACKLOG: &str = "Backlog";
const TODO: &str = "Todo";
const REVIEW: &str = "Review";
const DONE: &str = "Done";
const DEFAULT_LANES: [(&str, bool); 5] = [
    (BACKLOG, false),
    (TODO, false),
    ("In progress", false),
    (REVIEW, false),
    (DONE, true),
];
const TITLE: &str = "Retry the flaky upload";
const OTHER_TITLE: &str = "Write the release notes";
const EDITED_TITLE: &str = "Retry uploads with backoff";
const DESCRIPTION: &str = "Uploads fail **twice** a day.";
const LABEL: &str = "bug";
const OTHER_LABEL: &str = "docs";
const NEW_LANE: &str = "QA";
const RENAMED_LANE: &str = "Testing";
const STALE: &str = "stale";
const NOT_FOUND: &str = "not_found";
const INVALID: &str = "invalid";
const LANE_NOT_EMPTY: &str = "lane_not_empty";
const MANUAL: &str = "manual";

fn lanes(board: &Value) -> Vec<(&str, bool)> {
    board["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|lane| {
            (
                lane["name"].as_str().unwrap(),
                lane["done"].as_bool().unwrap(),
            )
        })
        .collect()
}

fn lane(board: &Value, name: &str) -> String {
    board["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lane| lane["name"] == name)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn card<'a>(board: &'a Value, title: &str) -> &'a Value {
    board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["title"] == title)
        .unwrap()
}

fn titles_in<'a>(board: &'a Value, lane: &str) -> Vec<&'a str> {
    board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|card| card["lane"] == lane)
        .map(|card| card["title"].as_str().unwrap())
        .collect()
}

/// The reply to a refused change, which answers `status` with `reason`.
fn refused(
    fixture: &Fixture,
    suffix: &str,
    body: Value,
    status: StatusCode,
    reason: &str,
) -> Value {
    let reply = fixture.post(suffix, body);
    assert_eq!(reply.status, status, "{}", reply.body);
    let refusal: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(refusal["reason"], reason, "{refusal}");
    refusal
}

#[test_case((); "default_lanes")]
fn a_board_starts_with_the_default_lanes_keyed_by_the_common_directory(_: ()) {
    let fixture = Fixture::new();

    let board = fixture.json(BOARD);

    assert_eq!(lanes(&board), DEFAULT_LANES);
    assert_eq!(board["cards"], json!([]));
    let common = fixture.root.path().join(GIT_DIR).canonicalize().unwrap();
    assert_eq!(board["repository"], common.to_str().unwrap());
    assert_eq!(fixture.json(BOARD)["clock"], board["clock"]);
}

#[test_case((); "cards")]
fn cards_are_created_edited_moved_archived_and_deleted(_: ()) {
    let fixture = Fixture::new();
    let start = fixture.json(BOARD);
    let todo = lane(&start, TODO);
    let board = fixture.ok(CREATE_CARD, json!({"title": TITLE}));
    let created = card(&board, TITLE).clone();
    assert_eq!(created["lane"], lane(&board, BACKLOG));
    let board = fixture.ok(
        CREATE_CARD,
        json!({"title": OTHER_TITLE, "description": DESCRIPTION, "labels": [OTHER_LABEL], "lane": todo}),
    );
    assert_eq!(card(&board, OTHER_TITLE)["labels"], json!([OTHER_LABEL]));

    let board = fixture.ok(
        UPDATE_CARD,
        json!({"card": created["id"], "revision": created["revision"], "title": EDITED_TITLE, "description": DESCRIPTION, "labels": [LABEL]}),
    );
    let edited = card(&board, EDITED_TITLE);
    assert_eq!(edited["description"], DESCRIPTION);
    assert_eq!(edited["labels"], json!([LABEL]));
    assert!(edited["revision"].as_u64() > created["revision"].as_u64());

    let other = card(&board, OTHER_TITLE)["id"].clone();
    let board = fixture.ok(
        MOVE_CARD,
        json!({"card": created["id"], "lane": todo, "before": other}),
    );
    assert_eq!(titles_in(&board, &todo), [EDITED_TITLE, OTHER_TITLE]);

    let revision = card(&board, EDITED_TITLE)["revision"].clone();
    let board = fixture.ok(
        UPDATE_CARD,
        json!({"card": created["id"], "revision": revision, "archived": true}),
    );
    assert!(card(&board, EDITED_TITLE)["archivedAt"].is_u64());

    let board = fixture.ok(DELETE_CARD, json!({"card": other}));
    assert_eq!(titles_in(&board, &todo), [EDITED_TITLE]);
    assert!(board["clock"].as_u64() > start["clock"].as_u64());
}

#[test_case((); "lanes")]
fn lanes_are_created_renamed_moved_and_deleted_with_their_cards(_: ()) {
    let fixture = Fixture::new();
    let review = lane(&fixture.json(BOARD), REVIEW);
    let board = fixture.ok(CREATE_LANE, json!({"name": NEW_LANE, "after": review}));
    let added = lane(&board, NEW_LANE);
    assert_eq!(lanes(&board)[4], (NEW_LANE, false));

    let board = fixture.ok(
        UPDATE_LANE,
        json!({"lane": added, "name": RENAMED_LANE, "done": true}),
    );
    assert_eq!(lanes(&board)[4], (RENAMED_LANE, true));
    let backlog = lane(&board, BACKLOG);
    let board = fixture.ok(MOVE_LANE, json!({"lane": added, "before": backlog}));
    assert_eq!(lanes(&board)[0], (RENAMED_LANE, true));

    fixture.ok(CREATE_CARD, json!({"title": TITLE, "lane": added}));
    refused(
        &fixture,
        DELETE_LANE,
        json!({"lane": added}),
        StatusCode::CONFLICT,
        LANE_NOT_EMPTY,
    );
    let done = lane(&board, DONE);
    let board = fixture.ok(DELETE_LANE, json!({"lane": added, "moveTo": done}));
    assert_eq!(lanes(&board), DEFAULT_LANES);
    assert_eq!(titles_in(&board, &done), [TITLE]);
}

#[test_case((); "stale")]
fn an_edit_against_an_older_revision_answers_the_current_card(_: ()) {
    let fixture = Fixture::new();
    let board = fixture.ok(CREATE_CARD, json!({"title": TITLE}));
    let created = card(&board, TITLE).clone();
    fixture.ok(
        UPDATE_CARD,
        json!({"card": created["id"], "revision": created["revision"], "title": EDITED_TITLE}),
    );

    let refusal = refused(
        &fixture,
        UPDATE_CARD,
        json!({"card": created["id"], "revision": created["revision"], "title": OTHER_TITLE}),
        StatusCode::CONFLICT,
        STALE,
    );

    assert_eq!(refusal["current"]["title"], EDITED_TITLE);
    assert!(refusal["current"]["revision"].as_u64() > created["revision"].as_u64());
    assert!(refusal["error"].is_string());
}

#[test_case(CREATE_LANE, json!({"name": NEW_LANE, "before": CaudraId::generate(), "after": CaudraId::generate()}), StatusCode::BAD_REQUEST, INVALID, Some(BOTH_PLACES); "both_places")]
#[test_case(UPDATE_LANE, json!({"lane": CaudraId::generate()}), StatusCode::BAD_REQUEST, INVALID, Some(NO_LANE_CHANGE); "no_lane_change")]
#[test_case(CREATE_LANE, json!({"name": " "}), StatusCode::BAD_REQUEST, INVALID, None; "unnamed_lane")]
#[test_case(CREATE_CARD, json!({"title": ""}), StatusCode::BAD_REQUEST, INVALID, None; "untitled_card")]
#[test_case(DELETE_CARD, json!({"card": CaudraId::generate()}), StatusCode::NOT_FOUND, NOT_FOUND, None; "unknown_card")]
#[test_case(MOVE_LANE, json!({"lane": CaudraId::generate()}), StatusCode::NOT_FOUND, NOT_FOUND, None; "unknown_lane")]
fn invalid_changes_are_refused_with_a_reason(
    suffix: &str,
    body: Value,
    status: StatusCode,
    reason: &str,
    message: Option<&str>,
) {
    let fixture = Fixture::new();

    let refusal = refused(&fixture, suffix, body, status, reason);

    if let Some(message) = message {
        assert_eq!(refusal["error"], message);
    }
}

#[test_case((); "sessions")]
fn cards_list_only_the_linked_sessions_this_node_shows(_: ()) {
    let fixture = Fixture::new();
    let board = fixture.ok(CREATE_CARD, json!({"title": TITLE}));
    let created: CaudraId = serde_json::from_value(card(&board, TITLE)["id"].clone()).unwrap();
    let repository = Path::new(board["repository"].as_str().unwrap());
    let mut database = SessionDatabase::open_state(&fixture.server.state_dir).unwrap();
    let [shown, hidden] = [(); 2].map(|()| {
        let session = Session::<TranscriptMessage, Value, Value>::new(MODEL, ORIGIN_CWD);
        database.save(&session, None).unwrap();
        database
            .link_card_session(repository, created, session.id, LinkKind::Manual)
            .unwrap();
        session.id
    });
    let _private = SessionLease::acquire_private(&fixture.server.state_dir, hidden, true).unwrap();

    let board = fixture.json(BOARD);
    let sessions = &card(&board, TITLE)["sessions"];

    assert_eq!(sessions.as_array().unwrap().len(), 1, "{sessions}");
    assert_eq!(sessions[0]["session"], json!(shown));
    assert_eq!(sessions[0]["how"], MANUAL);
    assert!(sessions[0]["linkedAt"].is_u64());
}
