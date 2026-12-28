use std::sync::LazyLock;
use std::thread;

use caudra_storage::StateDir;
use caudra_storage::computer_history::{
    Binding, Retention, Snapshot, apply, authorize_archive, delete, mark_incomplete,
};
use caudra_storage::computers::{ComputerNode, ComputerRecord, ComputerStore};
use caudra_storage::id::{ComputerId, ItemId, MessageId, NodeId, SessionId};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::GENERAL;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Position;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::read::{
    CAUDRA, CAUDRA_EXPIRED, CAUDRA_OFF, CAUDRA_ON, FAILED, INCOMPLETE, NOT_KEPT, REASONING,
    REMOVED, SUMMARY, TOOL, YOU, enrollment,
};
use super::transcript::{INCOMPLETE_DETAIL, PARTIAL};
use super::{
    COPIED_TRANSCRIPT, COPY_KEY, ComputersAction, ComputersModal, KnownMachines, NEXT_KEY,
    NO_COMPUTERS, NO_SESSIONS, READING, TITLE, TRY_AGAIN, WEB_UI,
};
use crate::components::keybindings::key;
use crate::components::{Overlay, buffer_text, key as key_event};
use crate::repaint::Cadence;

const WIDTH: u16 = 140;
const HEIGHT: u16 = 50;
const VOLATILE: &str = "volatile";
const DEV: &str = "dev";
const BARE: &str = "bare";
const LABEL: &str = "Build\u{1b} box";
const PLAIN_LABEL: &str = "On Build box";
const SESSION: &str = "List the files";
const MODEL: &str = "mock/model";
const PROMPT: &str = "What is\u{1b}[2J here?";
const PLAIN_PROMPT: &str = "What is[2J here?";
const THOUGHT: &str = "I should look";
const TOOL_NAME: &str = "shell";
const OUTPUT: &str = "no such\u{9b}31m file";
const PLAIN_OUTPUT: &str = "no such31m file";
const SUMMARIZED: &str = "They asked for files";
const ANSWER: &str = "One \u{1b}[31mfile\u{7}";
const PLAIN_ANSWER: &str = "One [31mfile";
const CALL: &str = "call-1";
const REFUSED: &str = "the link storage refused";
const ENROLLED_AT: u64 = 10;
const ENDS_AT: u64 = 20;
const ARCHIVE: [u8; 32] = [7; 32];
const NO_ROW: &str = "the text is drawn on one row";
const CONTROL_DRAWN: &str = "a control character reached the screen";

static OWN: LazyLock<NodeId> = LazyLock::new(NodeId::generate);
static LINKED: LazyLock<NodeId> = LazyLock::new(NodeId::generate);

pub(crate) fn no_machines(_: &StateDir) -> Result<KnownMachines, String> {
    Ok(KnownMachines::default())
}

fn machines(_: &StateDir) -> Result<KnownMachines, String> {
    Ok(KnownMachines {
        own: Some(*OWN),
        labels: [(*LINKED, LABEL.to_owned())].into(),
    })
}

fn refused(_: &StateDir) -> Result<KnownMachines, String> {
    Err(REFUSED.to_owned())
}

struct Kept {
    _dir: TempDir,
    state: StateDir,
    db: SessionDatabase,
    store: ComputerStore,
}

impl Kept {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().into());
        Self {
            _dir: dir,
            db: SessionDatabase::open_state(&state).unwrap(),
            store: ComputerStore::open(&state).unwrap(),
            state,
        }
    }

    fn computer(&mut self, name: &str) -> ComputerId {
        let id = ComputerId::generate();
        self.store
            .insert(
                &ComputerRecord {
                    id,
                    name: name.to_owned(),
                    backend: String::new(),
                    image_ref: String::new(),
                    image_digest: None,
                    project: None,
                    created_by: String::new(),
                    created_ms: 0,
                    used_ms: 0,
                    desktop_port: None,
                    settings: String::new(),
                },
                GENERAL,
            )
            .unwrap();
        id
    }

    fn enroll(&mut self, id: ComputerId) {
        let lifecycle = self.store.lifecycle(id).unwrap().unwrap();
        self.store
            .enroll_node(&lifecycle, *OWN, *OWN, ARCHIVE, ENROLLED_AT)
            .unwrap();
    }

    fn session(&mut self, host: NodeId, computer: ComputerId, contents: &[Value]) -> SessionId {
        let binding = Binding {
            hub: *OWN,
            host,
            computer,
            enrollment: 1,
        };
        let session = SessionId::generate();
        let mut parent = Value::Null;
        let items: Vec<Value> = contents
            .iter()
            .map(|content| {
                let id = json!(ItemId::generate());
                let partial = content.get("tool_result").is_some();
                let item = json!({"id": id, "parent_id": parent, "supersedes": null,
                    "group_id": MessageId::generate(), "subagent": null, "partial": partial,
                    "content": content});
                parent = id;
                item
            })
            .collect();
        let snapshot: Snapshot = serde_json::from_value(json!({
            "version": 1, "binding": binding, "session": session, "revision": 1, "generation": 0,
            "title": SESSION, "model": MODEL, "created_at": 1, "updated_at": 1, "turns": 2,
            "pinned": false, "archived": false, "head": parent, "bookmarks": [], "items": items,
        }))
        .unwrap();
        authorize_archive(&self.db, &binding, session, Retention::Hub).unwrap();
        apply(&mut self.db, &binding, &snapshot, 0).unwrap();
        mark_incomplete(&self.db, &binding, session).unwrap();
        session
    }

    fn opened(&self) -> ComputersModal {
        let mut modal = ComputersModal::new();
        modal.open(&self.state, machines);
        settle(&mut modal);
        modal
    }
}

fn conversation() -> Vec<Value> {
    vec![
        json!({"assistant": {"text": SUMMARIZED, "summary": true}}),
        json!({"user": {"text": PROMPT}}),
        json!({"reasoning": {"text": THOUGHT}}),
        json!({"tool_call": {"call_id": CALL, "name": TOOL_NAME}}),
        json!({"tool_result": {"call_id": CALL, "text": OUTPUT, "is_error": true}}),
        json!({"assistant": {"text": ANSWER, "summary": false}}),
    ]
}

/// A computer with one session, opened as far as its transcript.
fn transcript() -> (Kept, ComputersModal) {
    let mut kept = Kept::new();
    let id = kept.computer(DEV);
    kept.session(*OWN, id, &conversation());
    let mut modal = kept.opened();
    press(&mut modal, KeyCode::Enter);
    press(&mut modal, KeyCode::Enter);
    (kept, modal)
}

fn draw(modal: &mut ComputersModal) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    terminal
        .draw(|frame| {
            modal.view(frame, frame.area());
        })
        .unwrap();
    buffer_text(terminal.backend().buffer())
}

/// Draws and polls until no read and no paint is under way.
fn settle(modal: &mut ComputersModal) -> String {
    loop {
        let drawn = draw(modal);
        if modal.cadence() == Cadence::IDLE {
            return drawn;
        }
        while !modal.poll().take() {
            thread::yield_now();
        }
    }
}

fn send(modal: &mut ComputersModal, key: KeyEvent) -> String {
    assert_eq!(modal.handle_key(key), ComputersAction::Consumed);
    settle(modal)
}

fn press(modal: &mut ComputersModal, code: KeyCode) -> String {
    send(modal, key_event(code))
}

/// Where `text` is drawn, in cells.
fn locate(drawn: &str, text: &str) -> Position {
    let cells: Vec<char> = drawn.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let at = cells
        .windows(text.len())
        .position(|cells| cells == text)
        .expect(NO_ROW) as u16;
    Position::new(at % WIDTH, at / WIDTH)
}

fn row_of(drawn: &str, text: &str) -> String {
    let row = usize::from(locate(drawn, text).y);
    let width = usize::from(WIDTH);
    drawn.chars().skip(row * width).take(width).collect()
}

#[test]
fn computers_are_listed_with_where_they_are_and_whether_caudra_is_on() {
    let mut kept = Kept::new();
    let on = kept.computer(DEV);
    kept.computer(BARE);
    kept.enroll(on);
    let removed = ComputerId::generate();
    let linked = ComputerId::generate();
    let unknown = (NodeId::generate(), ComputerId::generate());
    kept.session(*OWN, on, &conversation());
    kept.session(*OWN, removed, &conversation());
    kept.session(*LINKED, linked, &conversation());
    kept.session(unknown.0, unknown.1, &conversation());
    let drawn = draw(&mut kept.opened());
    let rows = [
        (DEV.to_owned(), CAUDRA_ON.to_owned()),
        (BARE.to_owned(), CAUDRA_OFF.to_owned()),
        (removed.to_string(), REMOVED.to_owned()),
        (linked.to_string(), PLAIN_LABEL.to_owned()),
        (unknown.1.to_string(), format!("On {}", unknown.0)),
    ];
    for (name, detail) in rows {
        let row = row_of(&drawn, &format!(" {name} "));
        assert!(row.contains(&detail), "{row}");
    }
    assert!(drawn.contains(&WEB_UI[..WEB_UI.len() / 2]), "{drawn}");
    assert_eq!(drawn.matches(&on.to_string()).count(), 0);
}

#[test_case(None, CAUDRA_OFF ; "never_enrolled")]
#[test_case(Some(None), CAUDRA_ON ; "without_an_end")]
#[test_case(Some(Some(ENDS_AT + 1)), CAUDRA_ON ; "before_its_end")]
#[test_case(Some(Some(ENDS_AT)), CAUDRA_EXPIRED ; "at_its_end")]
fn caudra_is_on_until_its_enrollment_ends(expires_at: Option<Option<u64>>, expected: &str) {
    let node = expires_at.map(|expires_at| ComputerNode {
        computer: ComputerId::generate(),
        hub: *OWN,
        host: *OWN,
        revision: 1,
        expires_at,
        archive_sha256: ARCHIVE,
        restart_revision: None,
        restart_verified: false,
    });
    assert_eq!(enrollment(node.as_ref(), ENDS_AT), expected);
}

#[test]
fn a_session_and_its_transcript_open_without_terminal_controls() {
    let mut kept = Kept::new();
    let id = kept.computer(DEV);
    kept.session(*OWN, id, &conversation());
    let mut modal = kept.opened();
    let sessions = press(&mut modal, KeyCode::Enter);
    let row = row_of(&sessions, SESSION);
    for part in [MODEL, "2 turns", INCOMPLETE] {
        assert!(row.contains(part), "{row}");
    }
    let text = press(&mut modal, KeyCode::Enter);
    let order = [
        INCOMPLETE_DETAIL,
        SUMMARY,
        SUMMARIZED,
        YOU,
        PLAIN_PROMPT,
        REASONING,
        THOUGHT,
        &format!("{TOOL} {TOOL_NAME} · {FAILED}"),
        PLAIN_OUTPUT,
        PARTIAL,
        CAUDRA,
        PLAIN_ANSWER,
    ];
    let mut after = 0;
    for part in order {
        let found = text[after..].find(part);
        after += found.unwrap_or_else(|| panic!("{part} is out of place in {text}"));
    }
    assert!(!text.contains(char::is_control), "{CONTROL_DRAWN}");
}

#[test]
fn a_transcript_is_copied_without_terminal_controls() {
    let (_kept, mut modal) = transcript();
    let ComputersAction::Copy { text, label } =
        modal.handle_key(key_event(KeyCode::Char(COPY_KEY)))
    else {
        panic!("{COPY_KEY} copies the transcript");
    };
    assert_eq!(label, COPIED_TRANSCRIPT);
    assert!(text.contains(PLAIN_PROMPT) && text.contains(PLAIN_OUTPUT));
    assert!(
        text.chars()
            .all(|character| character == '\n' || !character.is_control())
    );
}

#[test]
fn each_level_shows_that_it_is_reading_until_its_read_lands() {
    let mut kept = Kept::new();
    let id = kept.computer(DEV);
    kept.session(*OWN, id, &conversation());
    let mut modal = ComputersModal::new();
    modal.open(&kept.state, machines);
    for expected in [DEV, SESSION, PLAIN_PROMPT] {
        let reading = draw(&mut modal);
        assert!(reading.contains(READING), "{reading}");
        assert!(!reading.contains(expected), "{reading}");
        assert_eq!(modal.cadence(), Cadence::PENDING);
        let read = settle(&mut modal);
        assert!(read.contains(expected) && !read.contains(READING), "{read}");
        let _ = modal.handle_key(key_event(KeyCode::Enter));
    }
}

#[test]
fn an_empty_state_directory_has_no_computers_and_stays_empty() {
    let dir = TempDir::new().unwrap();
    let mut modal = ComputersModal::new();
    modal.open(&StateDir::from_path(dir.path().into()), machines);
    assert!(settle(&mut modal).contains(NO_COMPUTERS));
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn an_ephemeral_run_shows_what_the_persistent_state_keeps_and_writes_nothing() {
    let mut kept = Kept::new();
    kept.computer(DEV);
    let volatile = kept.state.path().join(VOLATILE);
    let mut modal = ComputersModal::new();
    modal.open(
        &StateDir::split(volatile.clone(), kept.state.path().into()),
        machines,
    );
    assert!(settle(&mut modal).contains(DEV));
    assert!(!volatile.exists());
}

#[test_case(machines ; "nothing_kept")]
#[test_case(no_machines ; "no_own_id")]
fn a_computer_without_kept_sessions_says_so(
    machines: fn(&StateDir) -> Result<KnownMachines, String>,
) {
    let mut kept = Kept::new();
    kept.computer(DEV);
    let mut modal = ComputersModal::new();
    modal.open(&kept.state, machines);
    assert!(settle(&mut modal).contains(DEV));
    assert!(press(&mut modal, KeyCode::Enter).contains(NO_SESSIONS));
}

#[test]
fn a_failed_read_says_why_and_a_refresh_reads_again() {
    let mut kept = Kept::new();
    let mut modal = ComputersModal::new();
    modal.open(&kept.state, refused);
    let failed = settle(&mut modal);
    assert!(failed.contains(REFUSED) && failed.contains(TRY_AGAIN));
    let mut modal = kept.opened();
    kept.computer(DEV);
    assert!(!draw(&mut modal).contains(DEV));
    assert!(send(&mut modal, key::REFRESH.to_key_event()).contains(DEV));
}

#[test]
fn a_session_deleted_meanwhile_fails_to_open_and_says_why() {
    let mut kept = Kept::new();
    let id = kept.computer(DEV);
    let session = kept.session(*OWN, id, &conversation());
    let mut modal = kept.opened();
    press(&mut modal, KeyCode::Enter);
    let binding = Binding {
        hub: *OWN,
        host: *OWN,
        computer: id,
        enrollment: 1,
    };
    delete(&kept.db, &binding, session).unwrap();
    let failed = press(&mut modal, KeyCode::Enter);
    assert!(failed.contains(NOT_KEPT) && failed.contains(TRY_AGAIN));
    let listed = press(&mut modal, KeyCode::Esc);
    assert!(listed.contains(SESSION));
    assert!(send(&mut modal, key::REFRESH.to_key_event()).contains(NO_SESSIONS));
}

#[test]
fn escape_goes_back_a_level_and_then_closes() {
    let (_kept, mut modal) = transcript();
    assert!(draw(&mut modal).contains(PLAIN_PROMPT));
    assert!(press(&mut modal, KeyCode::Esc).contains(SESSION));
    let computers = press(&mut modal, KeyCode::Esc);
    assert!(computers.contains(TITLE) && computers.contains(DEV));
    press(&mut modal, KeyCode::Esc);
    assert!(!modal.is_open());
}

#[test_case(0 ; "computers")]
#[test_case(1 ; "sessions")]
#[test_case(2 ; "transcript")]
fn ctrl_c_closes_every_level(depth: usize) {
    let (_kept, mut modal) = transcript();
    for _ in depth..2 {
        press(&mut modal, KeyCode::Esc);
    }
    send(&mut modal, key::QUIT.to_key_event());
    assert!(!modal.is_open());
}

#[test]
fn a_search_and_the_selection_outlive_the_level_they_opened() {
    let mut kept = Kept::new();
    kept.computer(BARE);
    kept.computer(DEV);
    let mut modal = kept.opened();
    assert!(modal.handle_text(DEV, true));
    let sessions = press(&mut modal, KeyCode::Enter);
    assert!(sessions.contains(&format!("Sessions in {DEV}")));
    let computers = press(&mut modal, KeyCode::Esc);
    assert!(computers.contains(DEV) && !computers.contains(BARE));
}

#[test]
fn a_click_opens_a_computer() {
    let mut kept = Kept::new();
    kept.computer(DEV);
    let mut modal = kept.opened();
    let Position { x: column, y: row } = locate(&draw(&mut modal), DEV);
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let _ = modal.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert!(settle(&mut modal).contains(NO_SESSIONS));
    assert!(press(&mut modal, KeyCode::Esc).contains(DEV));
}

#[test]
fn a_long_transcript_scrolls_and_jumps_between_messages() {
    let long = format!("first\n{}last", "line\n".repeat(usize::from(HEIGHT) * 2));
    let mut kept = Kept::new();
    let id = kept.computer(DEV);
    kept.session(
        *OWN,
        id,
        &[
            json!({"user": {"text": long}}),
            json!({"user": {"text": PROMPT}}),
        ],
    );
    let mut modal = kept.opened();
    press(&mut modal, KeyCode::Enter);
    let top = press(&mut modal, KeyCode::Enter);
    assert!(top.contains("first") && !top.contains(PLAIN_PROMPT));
    let next = press(&mut modal, KeyCode::Char(NEXT_KEY));
    assert!(next.contains(PLAIN_PROMPT) && !next.contains("first"));
}
