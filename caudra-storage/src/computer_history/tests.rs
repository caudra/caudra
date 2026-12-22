use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::{
    Apply, Binding, Content, HistoryError, MAX_SNAPSHOT_BYTES, MAX_TEXT, Retention, Snapshot,
    acknowledge, apply, archive, archived_sessions, authorize_archive, delete, mark_incomplete,
    pending, retention, set_bookmarks, snapshot,
};
use crate::StateDir;
use crate::id::{ComputerId, ItemId, MessageId, NodeId, SessionId};
use crate::sessions::{Session, SessionDatabase, SessionLease};

const MODEL: &str = "test-model";
const PRIVATE: &str = "/guest/private";
const RENAMED: &str = "New title";
const RESULT: &str = "tool result";
const STREAM: &str = "worker";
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
    assert!(saved.items[0].missing_media && saved.items[1].missing_media);
    assert!(matches!(&saved.items[1].content, Content::ToolResult { text, .. } if text == RESULT));
    assert_eq!(saved.items[2].subagent.as_deref(), Some(STREAM));
    assert!(
        !String::from_utf8(saved.encode().unwrap())
            .unwrap()
            .contains(PRIVATE)
    );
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
        apply(&mut hub, &scope, &first, Some(0)),
        Err(HistoryError::Private)
    ));
    authorize_archive(&hub, &scope, id, Retention::Hub).unwrap();
    assert!(archived_sessions(&hub, &scope, None).unwrap().is_empty());
    assert!(snapshot(&guest, &other, id).unwrap().is_none());
    assert!(matches!(
        apply(&mut hub, &other, &first, None),
        Err(HistoryError::Binding)
    ));
    assert_eq!(apply(&mut hub, &scope, &first, None).unwrap(), Apply::Ack);
    let state = hub.state_dir().clone();
    drop(hub);
    let mut hub = SessionDatabase::open_state(&state).unwrap();
    assert!(matches!(
        authorize_archive(&hub, &scope, id, Retention::Hub),
        Err(HistoryError::Conflict)
    ));
    assert_eq!(apply(&mut hub, &scope, &first, None).unwrap(), Apply::Ack);
    assert!(hub.session_title(id).unwrap().is_none());
    assert_eq!(archived_sessions(&hub, &scope, None).unwrap(), [id]);
    assert!(archive(&hub, &other, id).unwrap().is_none());
    guest.set_pinned(id, true).unwrap();
    session.meta.rewrite_generation += 1;
    session.push_message(user(ItemId::generate()));
    guest.save(&session, None).unwrap();
    let latest = read(&guest, &scope, id);
    for base in [None, Some(0)] {
        assert_eq!(
            apply(&mut hub, &scope, &latest, base).unwrap(),
            Apply::Resnapshot {
                after: first.revision
            }
        );
        assert!(archive(&hub, &scope, id).unwrap().unwrap().snapshot == first);
    }
    assert_eq!(
        apply(&mut hub, &scope, &latest, Some(first.revision)).unwrap(),
        Apply::Ack
    );
    acknowledge(&guest, &scope, &latest).unwrap();
    assert!(pending(&guest, &scope, None).unwrap().is_empty());
    let mut conflict = latest.clone();
    conflict.title = RENAMED.into();
    assert!(matches!(
        apply(&mut hub, &scope, &conflict, None),
        Err(HistoryError::Conflict)
    ));
    conflict.revision += 1;
    conflict.generation -= 1;
    assert!(matches!(
        apply(&mut hub, &scope, &conflict, None),
        Err(HistoryError::Conflict)
    ));
    mark_incomplete(&hub, &scope).unwrap();
    assert_eq!(apply(&mut hub, &scope, &latest, None).unwrap(), Apply::Ack);
    let archived = archive(&hub, &scope, id).unwrap().unwrap();
    assert!(archived.incomplete && archived.snapshot == latest);
    delete(&hub, &scope, id).unwrap();
    drop(hub);
    let mut hub = SessionDatabase::open_state(&state).unwrap();
    assert!(matches!(
        authorize_archive(&hub, &scope, id, Retention::Hub),
        Err(HistoryError::Conflict)
    ));
    assert_eq!(
        apply(&mut hub, &scope, &latest, Some(0)).unwrap(),
        Apply::Deleted
    );
    assert!(archive(&hub, &scope, id).unwrap().is_none());
    assert!(archived_sessions(&hub, &scope, None).unwrap().is_empty());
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
    assert!(Snapshot::decode(&serde_json::to_vec(&extra).unwrap()).is_err());
    assert!(matches!(
        Snapshot::decode(&vec![0; MAX_SNAPSHOT_BYTES + 1]),
        Err(HistoryError::Limit)
    ));
    let mut invalid = saved.clone();
    invalid.version += 1;
    assert!(matches!(
        apply(&mut db, &scope, &invalid, Some(0)),
        Err(HistoryError::Invalid)
    ));
    let mut invalid = saved.clone();
    invalid.items.push(invalid.items[0].clone());
    assert!(matches!(
        apply(&mut db, &scope, &invalid, Some(0)),
        Err(HistoryError::Invalid)
    ));
    let mut invalid = saved;
    invalid.items[0].content = Content::User {
        text: "x".repeat(MAX_TEXT + 1),
    };
    assert!(matches!(
        apply(&mut db, &scope, &invalid, Some(0)),
        Err(HistoryError::Limit)
    ));
    assert!(archived_sessions(&db, &scope, None).unwrap().is_empty());
}
