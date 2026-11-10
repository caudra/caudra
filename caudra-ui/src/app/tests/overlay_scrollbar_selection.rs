use super::{App, Msg, TEST_AREA, cmd, test_app};
use crate::components::Overlay;
use crate::selection::{SelectionState, SelectionZone};
use caudra_workbench::scroll::SCROLLBAR_THUMB;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use test_case::test_case;

const DRAG_ROWS: u16 = 3;
const SWEEP_START: u16 = 12;
const SWEEP_END: u16 = 4;
const NO_THUMB: &str = "the overlay must draw a scrollbar thumb";
const NO_SELECTION: &str = "a scrollbar gesture must not start or keep a text selection";
const NOT_SCROLLED: &str = "dragging the thumb must scroll the list";
const CLOSED: &str = "a scrollbar gesture must leave the overlay open";
const NOT_SELECTED: &str = "a drag across the rows must still select their text";

struct Picker {
    open: fn(&mut App),
    shown: fn(&App) -> bool,
    contains: fn(&App, Position) -> bool,
}

const LOGIN: Picker = Picker {
    open: |app| {
        app.execute_command(cmd("/login"), 0);
    },
    shown: |app| app.login_picker.is_open(),
    contains: |app, at| app.login_picker.contains(at),
};

const THEME: Picker = Picker {
    open: |app| app.theme_picker.open(),
    shown: |app| app.theme_picker.is_open(),
    contains: |app, at| app.theme_picker.contains(at),
};

fn draw(app: &mut App) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(TEST_AREA.width, TEST_AREA.height)).unwrap();
    terminal.draw(|frame| app.view(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn thumb(app: &mut App, picker: &Picker) -> Position {
    let buffer = draw(app);
    buffer
        .area
        .positions()
        .find(|&at| buffer[at].symbol() == SCROLLBAR_THUMB && (picker.contains)(app, at))
        .expect(NO_THUMB)
}

fn opened(picker: &Picker) -> (App, Position) {
    let mut app = test_app();
    (picker.open)(&mut app);
    assert!((picker.shown)(&app), "{CLOSED}");
    let thumb = thumb(&mut app, picker);
    (app, thumb)
}

fn send(app: &mut App, kind: MouseEventKind, at: Position) {
    app.update(Msg::Mouse(MouseEvent {
        kind,
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    }));
}

#[test_case(LOGIN ; "login")]
#[test_case(THEME ; "theme")]
fn thumb_drag_scrolls_without_selecting(picker: Picker) {
    let (mut app, grabbed) = opened(&picker);
    let below = Position::new(grabbed.x, grabbed.y + DRAG_ROWS);
    let body = Position::new(grabbed.x - SWEEP_START, below.y);

    for (kind, at) in [
        (MouseEventKind::Down(MouseButton::Left), grabbed),
        (MouseEventKind::Drag(MouseButton::Left), below),
        (MouseEventKind::Drag(MouseButton::Left), body),
        (MouseEventKind::Up(MouseButton::Left), body),
    ] {
        send(&mut app, kind, at);
        assert!(app.selection_state.is_none(), "{NO_SELECTION}");
        assert!((picker.shown)(&app), "{CLOSED}");
    }
    assert!(thumb(&mut app, &picker).y > grabbed.y, "{NOT_SCROLLED}");
}

#[test_case(LOGIN ; "login")]
#[test_case(THEME ; "theme")]
fn body_drag_still_selects(picker: Picker) {
    let (mut app, thumb) = opened(&picker);
    let start = Position::new(thumb.x - SWEEP_START, thumb.y);
    let end = Position::new(thumb.x - SWEEP_END, thumb.y);

    send(&mut app, MouseEventKind::Down(MouseButton::Left), start);
    send(&mut app, MouseEventKind::Drag(MouseButton::Left), end);
    send(&mut app, MouseEventKind::Up(MouseButton::Left), end);

    let Some(SelectionState::PendingCopy { sel }) = &app.selection_state else {
        panic!("{NOT_SELECTED}");
    };
    assert_eq!(sel.zone, SelectionZone::Overlay, "{NOT_SELECTED}");
}
