use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::{
    Apply, Binding, Content, HistoryError, MAX_HISTORY_TEXT, MAX_TEXT, Retention, Snapshot,
    acknowledge, any_incomplete, apply, archive, archives, authorize_archive, delete,
    every_archive, is_pending, kept_computers, mark_complete, mark_incomplete, pending, retention,
    set_bookmarks, snapshot, withdraw,
};
use crate::StateDir;
use crate::id::{ComputerId, ItemId, MessageId, NodeId, SessionId};
use crate::sessions::{Session, SessionDatabase, SessionLease};

const MODEL: &str = "test-model";
const PRIVATE: &str = "/guest/private";
const RENAMED: &str = "New title";
const RESULT: &str = "tool result";
const STREAM: &str = "worker";
const REMINDER: &str = "<system-reminder>\n# Environment\n</system-reminder>";
type TestSession = Session<Value, Value, Value>;

fn binding() -> Binding {
    Binding {
        hub: NodeId::generate(),
        host: NodeId::generate(),
        computer: ComputerId::generate(),
        enrollment: 1,
    }
}

fn database() -> (TempDir, SessionDatabase) {
    let dir = TempDir::new().unwrap();
    let db = SessionDatabase::open_state(&StateDir::from_path(dir.path().into())).unwrap();
    (dir, db)
}

fn user(id: ItemId) -> Value {
    json!({"id": id, "group_id": MessageId::generate(), "type": "user", "display_text": "question", "text": PRIVATE, "images": [{"path": PRIVATE}]})
}

fn read(db: &SessionDatabase, scope: &Binding, id: SessionId) -> Snapshot {
    snapshot(db, scope, id).unwrap().unwrap()
}

fn listed(db: &SessionDatabase, scope: &Binding) -> Vec<SessionId> {
    archives(db, scope.hub, scope.host, scope.computer, None)
        .unwrap()
        .into_iter()
        .map(|entry| entry.session)
        .collect()
}

#[test_case(None; "ordinary")]
#[test_case(Some(Retention::GuestOnly); "guest_only")]
fn no_backfill(choice: Option<Retention>) {
    let (_dir, mut db) = database();
    let scope = binding();
    let mut session = TestSession::new(MODEL, PRIVATE);
    let cursor = match choice.clone() {
        None => db.save(&session, None).unwrap(),
        Some(retention) => db
            .create_computer_session(&session, &scope, retention)
            .unwrap(),
    };
    assert!(matches!(
        db.create_computer_session(&session, &scope, Retention::Hub),
        Err(HistoryError::NotNew)
    ));
    session.push_message(user(ItemId::generate()));
    db.save(&session, Some(&cursor)).unwrap();
    db.set_pinned(session.id, true).unwrap();
    assert_eq!(retention(&db, &scope, session.id).unwrap(), choice);
    assert!(pending(&db, &scope, None).unwrap().is_empty());
    assert!(snapshot(&db, &scope, session.id).unwrap().is_none());
}

#[test_case(false; "explicit_incognito")]
#[test_case(true; "ephemeral_database")]
fn private_sessions_never_register(ephemeral: bool) {
    let dir = TempDir::new().unwrap();
    let state = StateDir::from_path(dir.path().into());
    let state = if ephemeral {
        StateDir::split(dir.path().join("volatile"), state.path().into())
    } else {
        state
    };
    let mut db = SessionDatabase::open_state(&state).unwrap();
    let choice = if ephemeral {
        Retention::Hub
    } else {
        Retention::Incognito
    };
    let session = TestSession::new(MODEL, PRIVATE);
    assert!(matches!(
        db.create_computer_session(&session, &binding(), choice),
        Err(HistoryError::Private)
    ));
    assert!(db.session_title(session.id).unwrap().is_none());
    let count: i64 = db
        .connection()
        .query_row("SELECT count(*) FROM computer_history", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn projection_tracks_committed_edits_not_executable_state() {
    let (_dir, mut db) = database();
    let scope = binding();
    let mut session = TestSession::new(MODEL, PRIVATE);
    let id = session.id;
    let cursor = db
        .create_computer_session(&session, &scope, Retention::Hub)
        .unwrap();
    let initial = read(&db, &scope, id);
    let first = ItemId::generate();
    let last = ItemId::generate();
    session.meta.input_draft = Some(PRIVATE.into());
    session.meta.plan_path = Some(PRIVATE.into());
    session.meta.history_head = Some(last);
    session.push_message(user(first));
    session.push_message(json!({"id": last, "parent_id": first, "group_id": MessageId::generate(), "type": "tool_result", "call_id": STREAM, "content": RESULT, "is_error": false, "output_ref": {"file": PRIVATE}}));
    session.set_subagent_messages(STREAM.into(), vec![user(ItemId::generate())]);
    session.insert_tool_output(STREAM.into(), json!({"Plain": {"state": PRIVATE}}));
    assert!(read(&db, &scope, id).items.is_empty());
    db.save(&session, Some(&cursor)).unwrap();
    acknowledge(&db, &scope, &initial).unwrap();
    assert_eq!(pending(&db, &scope, None).unwrap(), [id]);
    assert!(pending(&db, &scope, Some(id)).unwrap().is_empty());
    set_bookmarks(&db, &scope, id, &[first, last]).unwrap();
    db.set_pinned(id, true).unwrap();
    let reader = SessionDatabase::open_read_only(db.state_dir()).unwrap();
    let saved = read(&reader, &scope, id);
    assert_eq!(saved.revision, initial.revision + 3);
    assert!(saved.pinned);
    assert_eq!(saved.bookmarks, [first, last]);
    assert_eq!(saved.head, Some(last));
    assert_eq!(saved.items.len(), 3);
    assert!(saved.items[0].partial && saved.items[1].partial);
    assert!(matches!(&saved.items[1].content, Content::ToolResult { text, .. } if text == RESULT));
    assert_eq!(saved.items[2].subagent.as_deref(), Some(STREAM));
    assert!(!serde_json::to_string(&saved).unwrap().contains(PRIVATE));
    acknowledge(&db, &scope, &saved).unwrap();
    assert!(pending(&db, &scope, None).unwrap().is_empty());
    session.replace_messages(vec![user(first)]);
    session.meta.history_head = Some(first);
    session.meta.rewrite_generation += 1;
    db.save(&session, None).unwrap();
    assert!(matches!(
        acknowledge(&db, &scope, &saved),
        Err(HistoryError::Conflict)
    ));
    let lease = SessionLease::acquire(db.state_dir(), id).unwrap();
    db.rename(&lease, RENAMED).unwrap();
    let rewritten = read(&reader, &scope, id);
    assert_eq!(rewritten.title, RENAMED);
    assert_eq!(rewritten.revision, saved.revision + 2);
    assert_eq!(rewritten.generation, saved.generation + 1);
    assert_eq!(rewritten.bookmarks, [first]);
    assert!(rewritten.items.iter().all(|item| item.id != last));
}

#[test]
fn failed_save_rolls_back_dirty_revision() {
    let (_dir, mut db) = database();
    let scope = binding();
    let mut session = TestSession::new(MODEL, PRIVATE);
    let cursor = db
        .create_computer_session(&session, &scope, Retention::Hub)
        .unwrap();
    let saved = read(&db, &scope, session.id);
    acknowledge(&db, &scope, &saved).unwrap();
    db.connection().execute_batch("CREATE TEMP TRIGGER fail_save BEFORE INSERT ON main_history_items BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
    session.push_message(user(ItemId::generate()));
    assert!(db.save(&session, Some(&cursor)).is_err());
    assert!(pending(&db, &scope, None).unwrap().is_empty());
    assert!(read(&db, &scope, session.id) == saved);
}

#[test]
fn gap_recovery_retry_and_deletion_survive_restart() {
    let (_guest, mut guest) = database();
    let (_hub, mut hub) = database();
    let scope = binding();
    let other = Binding {
        enrollment: scope.enrollment + 1,
        ..scope.clone()
    };
    let mut session = TestSession::new(MODEL, PRIVATE);
    let id = session.id;
    guest
        .create_computer_session(&session, &scope, Retention::Hub)
        .unwrap();
    let first = read(&guest, &scope, id);
    for choice in [Retention::GuestOnly, Retention::Incognito] {
        assert!(matches!(
            authorize_archive(&hub, &scope, id, choice),
            Err(HistoryError::Private)
        ));
    }
    assert!(matches!(
        apply(&mut hub, &scope, &first, 0),
        Err(HistoryError::Private)
    ));
    authorize_archive(&hub, &scope, id, Retention::Hub).unwrap();
    assert!(listed(&hub, &scope).is_empty());
    assert!(snapshot(&guest, &other, id).unwrap().is_none());
    assert!(matches!(
        apply(&mut hub, &other, &first, 0),
        Err(HistoryError::Binding)
    ));
    assert_eq!(apply(&mut hub, &scope, &first, 0).unwrap(), Apply::Ack);
    let state = hub.state_dir().clone();
    drop(hub);
    let mut hub = SessionDatabase::open_state(&state).unwrap();
    assert!(matches!(
        authorize_archive(&hub, &scope, id, Retention::Hub),
        Err(HistoryError::Conflict)
    ));
    assert_eq!(apply(&mut hub, &scope, &first, 0).unwrap(), Apply::Ack);
    assert!(hub.session_title(id).unwrap().is_none());
    assert_eq!(listed(&hub, &scope), [id]);
    assert!(archive(&hub, &other, id).unwrap().is_none());
    guest.set_pinned(id, true).unwrap();
    session.meta.rewrite_generation += 1;
    session.push_message(user(ItemId::generate()));
    guest.save(&session, None).unwrap();
    let latest = read(&guest, &scope, id);
    assert_eq!(
        apply(&mut hub, &scope, &latest, 0).unwrap(),
        Apply::Resnapshot {
            after: first.revision
        }
    );
    assert!(archive(&hub, &scope, id).unwrap().unwrap().snapshot == first);
    assert_eq!(
        apply(&mut hub, &scope, &latest, first.revision).unwrap(),
        Apply::Ack
    );
    acknowledge(&guest, &scope, &latest).unwrap();
    assert!(pending(&guest, &scope, None).unwrap().is_empty());
    let mut conflict = latest.clone();
    conflict.title = RENAMED.into();
    assert!(matches!(
        apply(&mut hub, &scope, &conflict, latest.revision),
        Err(HistoryError::Conflict)
    ));
    conflict.revision += 1;
    conflict.generation -= 1;
    assert!(matches!(
        apply(&mut hub, &scope, &conflict, latest.revision),
        Err(HistoryError::Conflict)
    ));
    mark_incomplete(&hub, &scope, id).unwrap();
    assert_eq!(apply(&mut hub, &scope, &latest, 0).unwrap(), Apply::Ack);
    let archived = archive(&hub, &scope, id).unwrap().unwrap();
    assert!(archived.incomplete && archived.snapshot == latest);
    assert!(any_incomplete(&hub, &scope).unwrap() && !any_incomplete(&hub, &other).unwrap());
    mark_complete(&hub, &scope).unwrap();
    assert!(!any_incomplete(&hub, &scope).unwrap());
    delete(&hub, &scope, id).unwrap();
    drop(hub);
    let mut hub = SessionDatabase::open_state(&state).unwrap();
    assert!(matches!(
        authorize_archive(&hub, &scope, id, Retention::Hub),
        Err(HistoryError::Conflict)
    ));
    assert_eq!(apply(&mut hub, &scope, &latest, 0).unwrap(), Apply::Deleted);
    assert!(archive(&hub, &scope, id).unwrap().is_none());
    assert!(listed(&hub, &scope).is_empty());
}

#[test]
fn invalid_payloads_cannot_create_an_archive() {
    let (_dir, mut db) = database();
    let scope = binding();
    let mut session = TestSession::new(MODEL, PRIVATE);
    db.create_computer_session(&session, &scope, Retention::Hub)
        .unwrap();
    session.push_message(user(ItemId::generate()));
    db.save(&session, None).unwrap();
    let saved = read(&db, &scope, session.id);
    let mut extra = serde_json::to_value(&saved).unwrap();
    extra["items"][0]["credentials"] = json!(PRIVATE);
    assert!(serde_json::from_value::<Snapshot>(extra).is_err());
    let mut invalid = saved.clone();
    invalid.version += 1;
    assert!(matches!(
        apply(&mut db, &scope, &invalid, 0),
        Err(HistoryError::Invalid)
    ));
    let mut invalid = saved.clone();
    invalid.items.push(invalid.items[0].clone());
    assert!(matches!(
        apply(&mut db, &scope, &invalid, 0),
        Err(HistoryError::Invalid)
    ));
    let mut invalid = saved;
    invalid.items[0].content = Content::User {
        text: "x".repeat(MAX_TEXT + 1),
    };
    assert!(matches!(
        apply(&mut db, &scope, &invalid, 0),
        Err(HistoryError::Limit)
    ));
    assert!(listed(&db, &scope).is_empty());
}

#[test]
fn archives_of_every_enrollment_are_listed_newest_first() {
    let (_guest, mut guest) = database();
    let (_hub, mut hub) = database();
    let first = binding();
    let second = Binding {
        enrollment: u64::from(u8::MAX) + 1,
        ..first.clone()
    };
    let elsewhere = Binding {
        computer: ComputerId::generate(),
        ..first.clone()
    };
    let mut ids = Vec::new();
    for scope in [&first, &second, &elsewhere] {
        let session = TestSession::new(MODEL, PRIVATE);
        guest
            .create_computer_session(&session, scope, Retention::Hub)
            .unwrap();
        authorize_archive(&hub, scope, session.id, Retention::Hub).unwrap();
        apply(&mut hub, scope, &read(&guest, scope, session.id), 0).unwrap();
        ids.push(session.id);
    }
    ids.truncate(2);
    ids.sort_unstable_by(|left, right| right.cmp(left));
    assert_eq!(listed(&hub, &first), ids);
    let page = archives(&hub, first.hub, first.host, first.computer, Some(ids[0])).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!((page[0].session, page[0].model.as_str()), (ids[1], MODEL));
    let entries = archives(&hub, first.hub, first.host, first.computer, None).unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry.enrollment == second.enrollment)
    );
    let every = every_archive(&hub, first.hub, first.host, first.computer).unwrap();
    assert_eq!(every, entries);
}

#[test]
fn a_kept_computer_is_named_once_and_only_to_its_own_hub() {
    let (_guest, mut guest) = database();
    let (_hub, mut hub) = database();
    let first = binding();
    let again = Binding {
        enrollment: first.enrollment + 1,
        ..first.clone()
    };
    let linked = Binding {
        host: NodeId::generate(),
        computer: ComputerId::generate(),
        ..first.clone()
    };
    let emptied = Binding {
        computer: ComputerId::generate(),
        ..first.clone()
    };
    for scope in [&first, &again, &linked, &emptied, &binding()] {
        let session = TestSession::new(MODEL, PRIVATE);
        guest
            .create_computer_session(&session, scope, Retention::Hub)
            .unwrap();
        authorize_archive(&hub, scope, session.id, Retention::Hub).unwrap();
        apply(&mut hub, scope, &read(&guest, scope, session.id), 0).unwrap();
        if scope == &emptied {
            delete(&hub, scope, session.id).unwrap();
        }
    }
    let mut kept = kept_computers(&hub, first.hub).unwrap();
    kept.sort_unstable();
    let mut expected = [first, linked].map(|scope| (scope.host, scope.computer));
    expected.sort_unstable();
    assert_eq!(kept, expected);
}

#[test]
fn a_withdrawn_session_stays_inside_the_computer() {
    let (_dir, mut db) = database();
    let scope = binding();
    let session = TestSession::new(MODEL, PRIVATE);
    let id = session.id;
    db.create_computer_session(&session, &scope, Retention::Hub)
        .unwrap();
    assert!(is_pending(&db, &scope, id).unwrap());
    withdraw(&db, &scope, id).unwrap();
    db.set_pinned(id, true).unwrap();
    assert!(!is_pending(&db, &scope, id).unwrap());
    assert_eq!(
        retention(&db, &scope, id).unwrap(),
        Some(Retention::GuestOnly)
    );
}

#[test]
fn a_transcript_follows_the_head_across_a_compaction() {
    let (_dir, mut db) = database();
    let scope = binding();
    let mut session = TestSession::new(MODEL, PRIVATE);
    let id = session.id;
    db.create_computer_session(&session, &scope, Retention::Hub)
        .unwrap();
    let [environment, asked, rewound, summary, latest] = [(); 5].map(|()| ItemId::generate());
    let say = |id: ItemId, parent: Option<ItemId>, supersedes: Option<ItemId>, text: &str| {
        json!({"id": id, "parent_id": parent, "supersedes": supersedes,
            "group_id": MessageId::generate(), "type": "user", "text": text})
    };
    session.replace_messages(vec![
        say(environment, None, None, REMINDER),
        say(
            asked,
            Some(environment),
            None,
            &format!("{REMINDER}{RESULT}"),
        ),
        say(rewound, Some(asked), None, RESULT),
        say(summary, None, Some(asked), RESULT),
        say(latest, Some(summary), None, RESULT),
    ]);
    let nested = ItemId::generate();
    session.set_subagent_messages(STREAM.into(), vec![say(nested, None, None, RESULT)]);
    session.meta.history_head = Some(latest);
    db.save(&session, None).unwrap();
    let transcript = read(&db, &scope, id).transcript();
    let shown: Vec<_> = transcript.iter().map(|item| item.id).collect();
    assert_eq!(shown, [asked, summary, latest, nested]);
    assert!(
        transcript
            .iter()
            .all(|item| matches!(&item.content, Content::User { text } if text == RESULT))
    );
}

#[test]
fn a_long_session_loses_its_oldest_tool_output_and_never_a_prompt() {
    let (_guest, mut guest) = database();
    let (_hub, mut hub) = database();
    let scope = binding();
    let mut session = TestSession::new(MODEL, PRIVATE);
    let id = session.id;
    guest
        .create_computer_session(&session, &scope, Retention::Hub)
        .unwrap();
    authorize_archive(&hub, &scope, id, Retention::Hub).unwrap();
    let long = "x".repeat(MAX_TEXT + 1);
    let output = || {
        json!({"id": ItemId::generate(), "group_id": MessageId::generate(), "type": "tool_result",
            "call_id": STREAM, "content": long, "is_error": false})
    };
    session.push_message(
        json!({"id": ItemId::generate(), "group_id": MessageId::generate(),
        "type": "user", "text": long}),
    );
    let full = MAX_HISTORY_TEXT / MAX_TEXT - 1;
    for _ in 0..full {
        session.push_message(output());
    }
    guest.save(&session, None).unwrap();
    let whole = read(&guest, &scope, id);
    assert!(
        whole
            .items
            .iter()
            .all(|item| item.partial && item.content.text().len() == MAX_TEXT)
    );
    apply(&mut hub, &scope, &whole, 0).unwrap();
    assert!(archive(&hub, &scope, id).unwrap().unwrap().snapshot == whole);

    session.push_message(output());
    guest.save(&session, None).unwrap();
    let trimmed = read(&guest, &scope, id);
    let empty = |items: &[super::Item]| {
        items
            .iter()
            .map(|item| item.content.text().is_empty())
            .collect::<Vec<_>>()
    };
    let shown = empty(&trimmed.items);
    let dropped = shown.iter().filter(|empty| **empty).count();
    assert!(!shown[0] && dropped > 1 && shown[1..=dropped].iter().all(|empty| *empty));
    apply(&mut hub, &scope, &trimmed, whole.revision).unwrap();

    session.push_message(output());
    guest.save(&session, None).unwrap();
    let grown = read(&guest, &scope, id);
    assert!(grown.items[..trimmed.items.len()] == trimmed.items);
}
