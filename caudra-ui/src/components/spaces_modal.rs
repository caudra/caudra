//! The `/space` modal: every space with what it spent, and a way to pause and
//! resume each. Every read and every change runs off the UI loop.

use caudra_agent::spaces;
use caudra_agent::spaces::owner::{self, Edit, OwnerError, SpaceChange};
use caudra_config::global_config_path;
use caudra_grab::grab_scope;
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::spaces::{ALL_SPACES, GENERAL, SpaceError};
use crossterm::event::{KeyEvent, MouseEvent};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use smol::Task;

use crate::components::docs_link::DocsTopic;
use crate::components::env_modal::CONFIRM_LABEL;
use crate::components::keybindings::key;
use crate::components::list_picker::{NO_MATCHES, PickerAction, PickerItem};
use crate::components::read_list::{Read, ReadList, finished};
use crate::components::tooltip::Tip;
use crate::components::{Hint, Overlay, ascii_key, plain_char};
use crate::repaint::{Cadence, Dirty};
use crate::theme;

/// Not Enter, which chose the space: a terminal repeats a key that is held.
const CONFIRM_KEY: char = ascii_key(CONFIRM_LABEL);
const TITLE: &str = " Spaces ";
/// How the history names a change made here.
const ACTOR: &str = "tui";
const INDENT: &str = "  ";
const SEPARATOR: &str = " · ";
const CURRENT: &str = "current";
const PAUSED: &str = "paused";
const SHOW_LIMITS: &str = "Run caudra space show NAME to see the limits of a space.";
const ONLY_GENERAL: &str = "You have only General. Create a space with caudra space new NAME.";
const PAUSE_OR_RESUME: &str = "pause or resume";
const CONFIRM: &str = "confirm";
const CANCEL: &str = "cancel";
const CLOSE: &str = "close";
const REFRESH: &str = "refresh";

#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub enum SpacesAction {
    Consumed,
    /// Text copied or cut from the search line.
    Copy(String),
}

#[derive(Default)]
pub struct SpacesModal {
    shown: Option<Shown>,
}

struct Shown {
    state: StateDir,
    session: SessionId,
    /// The space of `session` when the modal opened, if this machine knows it.
    current: Option<SpaceId>,
    list: ReadList<SpaceRow>,
    /// The space about to be paused or resumed, until that is confirmed and
    /// done.
    asked: Option<SpaceRow>,
    writing: Option<Task<Result<(), OwnerError>>>,
    /// Why the last choice changed nothing.
    refused: Option<String>,
}

#[derive(Clone)]
struct SpaceRow {
    id: SpaceId,
    name: String,
    label: String,
    path: String,
    detail: String,
    current: bool,
    paused: bool,
    /// The outermost space around this one that is paused.
    held_by: Option<String>,
    /// The revision of the spaces this row was read from.
    revision: u64,
}

impl SpaceRow {
    fn same(&self, other: &Self) -> bool {
        self.id == other.id
    }

    fn can_change(&self) -> bool {
        self.paused || (self.held_by.is_none() && self.id != ALL_SPACES)
    }
}

impl PickerItem for SpaceRow {
    fn label(&self) -> &str {
        &self.label
    }

    fn search_text(&self) -> &str {
        &self.path
    }

    fn detail(&self) -> Option<&str> {
        Some(&self.detail)
    }

    fn is_highlighted(&self) -> bool {
        self.current
    }
}

impl Shown {
    fn read(&mut self) {
        self.list
            .read(read_rows(&self.state, self.session, self.current));
    }

    /// Whether what the list shows is about to change.
    fn is_busy(&self) -> bool {
        self.writing.is_some() || self.list.is_reading()
    }

    fn poll(&mut self) -> Dirty {
        if let Some(answer) = finished(&mut self.writing) {
            // A question that somebody's change overtook stays open, on the
            // rows as they are now.
            if !matches!(answer, Err(OwnerError::Stale)) {
                self.asked = None;
            }
            self.refused = answer.err().map(|error| owner::sentence(&error));
            self.read();
            return Dirty::YES;
        }
        let first = self.list.rows().is_empty();
        let read = self.list.poll();
        if read == Dirty::YES {
            let rows = self.list.rows();
            self.asked = self.asked.take().and_then(|asked| {
                rows.iter()
                    .find(|row| row.same(&asked) && row.paused == asked.paused)
                    .filter(|row| row.can_change())
                    .cloned()
            });
            if first && let Some(current) = rows.iter().find(|row| row.current).cloned() {
                self.list.select(&current);
            }
        }
        read
    }

    fn choose(&mut self, row: SpaceRow) {
        if self.is_busy() {
            return;
        }
        self.refused = None;
        if row.can_change() {
            self.asked = Some(row);
        } else if let Some(outer) = &row.held_by {
            self.refused = Some(format!(
                "{outer} is paused, so this space waits too. Resume {outer}."
            ));
        } else {
            self.refused = Some(owner::sentence(&SpaceError::Baseline));
        }
    }

    fn confirm(&mut self) {
        if !self.is_busy()
            && let Some(row) = self.asked.clone()
        {
            self.refused = None;
            self.write(&row);
        }
    }

    fn cancel(&mut self) {
        if self.writing.is_none() {
            self.asked = None;
            self.refused = None;
        }
    }

    fn write(&mut self, row: &SpaceRow) {
        let state = self.state.clone();
        let (space, paused, revision) = (row.id, !row.paused, row.revision);
        self.writing = Some(smol::unblock(move || {
            let config = global_config_path().unwrap_or_default();
            let change = SpaceChange {
                paused: Some(paused),
                ..SpaceChange::default()
            };
            let edit = Edit::Change { space, change };
            owner::edit(&state, &config, revision, edit, ACTOR, true).map(drop)
        }));
    }

    /// What stands above the list, and the keys below it that go with it.
    fn describe(&mut self) {
        let mut lines: Vec<Line<'static>> = self
            .refused
            .iter()
            .map(|refused| Line::styled(refused.clone(), theme::current().error))
            .collect();
        match &self.asked {
            Some(row) => lines.push(question(row).into()),
            None if lines.is_empty() => lines.push(self.hint().into()),
            None => {}
        }
        self.list.picker.set_info_lines(Some(lines));
        self.list
            .picker
            .set_footer_builder(match self.asked.is_some() {
                true => question_footer,
                false => footer,
            });
    }

    fn hint(&self) -> &'static str {
        let is_built_in = |row: &SpaceRow| [ALL_SPACES, GENERAL].contains(&row.id);
        let rows = self.list.rows();
        match !rows.is_empty() && rows.iter().all(is_built_in) {
            true => ONLY_GENERAL,
            false => SHOW_LIMITS,
        }
    }
}

impl SpacesModal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens on the spaces in `state`, at the one `session` works in, if that
    /// is known: `current` when it opens.
    pub fn open(&mut self, state: &StateDir, session: SessionId, current: Option<SpaceId>) {
        self.close();
        self.shown = Some(Shown {
            state: state.clone(),
            session,
            current,
            list: ReadList::new(
                TITLE.to_owned(),
                NO_MATCHES,
                footer,
                SpaceRow::same,
                read_rows(state, session, current),
            ),
            asked: None,
            writing: None,
            refused: None,
        });
    }

    pub fn is_open(&self) -> bool {
        self.shown.is_some()
    }

    /// A change that is under way is still made.
    pub fn close(&mut self) {
        if let Some(writing) = self.shown.take().and_then(|shown| shown.writing) {
            writing.detach();
        }
    }

    pub fn contains(&self, position: Position) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|shown| shown.list.picker.contains(position))
    }

    pub(crate) fn text_input_active(&self) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|shown| shown.asked.is_none())
    }

    /// A question has nothing to type into, but it still owns the screen, so a
    /// paste never reaches the composer behind it.
    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        let Some(shown) = &mut self.shown else {
            return false;
        };
        shown.asked.is_some() || shown.list.picker.handle_text(text, paste)
    }

    pub fn scroll(&mut self, delta: i32) {
        if let Some(shown) = &mut self.shown
            && shown.asked.is_none()
        {
            shown.list.picker.scroll(delta);
        }
    }

    /// Picks up finished reads and changes. Nothing wakes the loop when one
    /// ends, so an unpolled modal sits on reading.
    pub fn poll(&mut self) -> Dirty {
        self.shown.as_mut().map_or(Dirty::NO, Shown::poll)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SpacesAction {
        let Some(shown) = &mut self.shown else {
            return SpacesAction::Consumed;
        };
        if key::REFRESH.matches(key) {
            if shown.writing.is_none() {
                shown.read();
            }
            return SpacesAction::Consumed;
        }
        if shown.asked.is_some() {
            if plain_char(&key) == Some(CONFIRM_KEY) {
                shown.confirm();
            } else if key::ESC.matches(key) || key::QUIT.matches(key) {
                shown.cancel();
            }
            return SpacesAction::Consumed;
        }
        let action = shown.list.answer(|picker| picker.handle_key(key));
        self.answer(action)
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> SpacesAction {
        let Some(shown) = &mut self.shown else {
            return SpacesAction::Consumed;
        };
        if shown.asked.is_some() {
            return match shown.list.picker.handle_footer_mouse(event) {
                Some(key) => self.handle_key(key),
                None => SpacesAction::Consumed,
            };
        }
        let action = shown.list.answer(|picker| picker.handle_mouse(event));
        self.answer(action)
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        grab_scope!("spaces_modal", area);
        let Some(shown) = &mut self.shown else {
            return Rect::default();
        };
        shown.describe();
        shown.list.picker.view(frame, area)
    }

    fn answer(&mut self, action: PickerAction<SpaceRow>) -> SpacesAction {
        match action {
            PickerAction::Select(row) => {
                if let Some(shown) = &mut self.shown {
                    shown.choose(row);
                }
            }
            PickerAction::Close => self.close(),
            PickerAction::Key(key) => return self.handle_key(key),
            PickerAction::Copy(text) => return SpacesAction::Copy(text),
            PickerAction::Consumed | PickerAction::Toggle(..) => {}
        }
        SpacesAction::Consumed
    }
}

impl Overlay for SpacesModal {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::Spaces)
    }

    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close();
    }

    fn cadence(&self) -> Cadence {
        let busy = self.shown.as_ref().is_some_and(Shown::is_busy);
        Cadence::when(busy, Cadence::PENDING)
    }

    fn tooltip(&self) -> Option<Tip> {
        self.shown.as_ref()?.list.picker.tooltip()
    }
}

fn read_rows(
    state: &StateDir,
    session: SessionId,
    current: Option<SpaceId>,
) -> Read<Vec<SpaceRow>> {
    let state = state.clone();
    smol::unblock(move || rows(&state, session, current).map_err(|error| owner::sentence(&error)))
}

fn rows(
    state: &StateDir,
    session: SessionId,
    current: Option<SpaceId>,
) -> Result<Vec<SpaceRow>, OwnerError> {
    let database = spaces::open(state)?;
    let spaces = database.spaces();
    let tree = spaces.tree()?;
    let current = match current {
        Some(_) => spaces.session_space(session)?.or(current),
        None => None,
    };
    tree.outline()
        .into_iter()
        .map(|(depth, space)| {
            let spent = owner::spent(&spaces, &tree, space.id)?;
            let held_by = tree
                .chain(space.id)
                .into_iter()
                .flatten()
                .find(|level| level.paused && level.id != space.id)
                .map(|level| level.name.clone());
            let is_current = current == Some(space.id);
            let pause = if space.paused {
                Some(PAUSED.to_owned())
            } else {
                held_by.as_ref().map(|outer| format!("{PAUSED} by {outer}"))
            };
            let detail: Vec<String> = is_current
                .then(|| CURRENT.to_owned())
                .into_iter()
                .chain(pause)
                .chain([spent.of(space.limits.budget.as_ref())])
                .collect();
            Ok(SpaceRow {
                id: space.id,
                name: space.name.clone(),
                label: format!("{}{}", INDENT.repeat(depth), space.name),
                path: tree.path(space.id),
                detail: detail.join(SEPARATOR),
                current: is_current,
                paused: space.paused,
                held_by,
                revision: tree.revision(),
            })
        })
        .collect()
}

fn question(SpaceRow { name, paused, .. }: &SpaceRow) -> String {
    match paused {
        true => format!(
            "Resume {name}? Turns that the pause stopped go on. \
             Press {CONFIRM_LABEL} to resume or Esc to cancel."
        ),
        false => format!(
            "Pause {name}? This stops the work in it and in the spaces inside it. Nothing starts \
             there until you resume it. Press {CONFIRM_LABEL} to pause or Esc to cancel."
        ),
    }
}

fn footer() -> Vec<Hint> {
    vec![
        Hint::bind(key::ENTER, PAUSE_OR_RESUME),
        Hint::bind(key::ESC, CLOSE),
        Hint::bind(key::REFRESH, REFRESH),
    ]
}

fn question_footer() -> Vec<Hint> {
    vec![
        Hint::char(CONFIRM_LABEL, CONFIRM),
        Hint::bind(key::ESC, CANCEL),
    ]
}

#[cfg(test)]
mod tests {
    use std::thread;

    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::{Budget, BudgetPeriod};
    use caudra_storage::spaces::{HubTree, Space, SpaceSpend, Spaces};
    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::AppSession;
    use crate::app::tests::private_tempdir;
    use crate::components::{buffer_text, key as key_event};

    const WIDTH: u16 = 120;
    const HEIGHT: u16 = 40;
    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const HUB: &str = "hub";
    const ALL: &str = "All spaces";
    const OUTER: &str = "Caudra";
    const INNER: &str = "Release";
    const RENAMED: &str = "Kernel";
    const YES: KeyCode = KeyCode::Char(CONFIRM_KEY);
    const SPENT: SpaceSpend = SpaceSpend {
        micros: 12_300_000,
        tokens: 0,
    };

    /// A machine with one space inside another.
    struct Nested {
        _folder: TempDir,
        state: StateDir,
        database: SessionDatabase,
        outer: SpaceId,
        inner: SpaceId,
    }

    impl Nested {
        fn new() -> Self {
            let folder = private_tempdir();
            let state = StateDir::from_path(folder.path().to_path_buf());
            let database = SessionDatabase::open_state(&state).unwrap();
            let spaces = database.spaces();
            let [outer, inner] = [OUTER, INNER].map(|name| spaces.made(name));
            spaces.changed(inner, |inner| {
                inner.parent = Some(outer);
                inner.limits.budget = Some(Budget {
                    usd: Some(20.0),
                    tokens: None,
                    per: BudgetPeriod::Week,
                });
            });
            Self {
                _folder: folder,
                state,
                database,
                outer,
                inner,
            }
        }

        fn spaces(&self) -> Spaces<'_> {
            self.database.spaces()
        }

        fn change(&self, space: SpaceId, change: impl FnOnce(&mut Space)) {
            self.spaces().changed(space, change);
        }

        fn is_paused(&self, space: SpaceId) -> bool {
            self.spaces().tree().unwrap().get(space).unwrap().paused
        }

        fn revision(&self) -> u64 {
            self.spaces().revision().unwrap()
        }
    }

    /// The modal over `state`, and what it shows once the spaces are read.
    fn opened(state: &StateDir, current: SpaceId) -> (SpacesModal, String) {
        let mut modal = SpacesModal::new();
        modal.open(state, SessionId::generate(), Some(current));
        let drawn = settle(&mut modal);
        (modal, drawn)
    }

    fn draw(modal: &mut SpacesModal) -> String {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal
            .draw(|frame| {
                modal.view(frame, frame.area());
            })
            .unwrap();
        buffer_text(terminal.backend().buffer())
    }

    /// Draws once no read and no change is under way.
    fn settle(modal: &mut SpacesModal) -> String {
        while modal.cadence() != Cadence::IDLE {
            if modal.poll() == Dirty::NO {
                thread::yield_now();
            }
        }
        draw(modal)
    }

    fn press(modal: &mut SpacesModal, code: KeyCode) -> String {
        assert_eq!(modal.handle_key(key_event(code)), SpacesAction::Consumed);
        settle(modal)
    }

    /// The first row that says `text`.
    fn row_of(drawn: &str, text: &str) -> String {
        let cells: Vec<char> = drawn.chars().collect();
        cells
            .chunks(usize::from(WIDTH))
            .map(|row| row.iter().collect::<String>())
            .find(|row| row.contains(text))
            .unwrap()
    }

    fn asks_about(name: &str) -> String {
        format!("Pause {name}?")
    }

    #[test]
    fn rows_say_what_they_spent_and_who_pauses_them() {
        let nested = Nested::new();
        nested.spaces().charge(nested.inner, SPENT).unwrap();
        nested.change(nested.outer, |space| space.paused = true);

        let (_, drawn) = opened(&nested.state, nested.inner);

        for (name, detail) in [
            (ALL, "  $12.30 this month"),
            (OUTER, "  paused · $12.30 this month"),
            (
                INNER,
                "  current · paused by Caudra · $12.30 of $20 this week",
            ),
        ] {
            let row = row_of(&drawn, name);
            assert!(row.contains(detail), "{row}");
        }
    }

    #[test]
    fn a_refresh_finds_the_session_where_it_is_now() {
        let mut nested = Nested::new();
        let mut session = AppSession::new(MODEL, CWD);
        session.set_space(Some(nested.outer));
        nested.database.save(&session, None).unwrap();
        let mut modal = SpacesModal::new();
        modal.open(&nested.state, session.id, Some(nested.outer));
        assert!(row_of(&settle(&mut modal), OUTER).contains(CURRENT));

        let moved = nested
            .spaces()
            .move_sessions(&[session.id], nested.inner, ACTOR);
        assert_eq!(moved.unwrap(), 1);
        let _ = modal.handle_key(key::REFRESH.to_key_event());
        let drawn = settle(&mut modal);

        assert!(!row_of(&drawn, OUTER).contains(CURRENT), "{drawn}");
        assert!(row_of(&drawn, INNER).contains(CURRENT), "{drawn}");
    }

    #[test_case(false, &asks_about(OUTER) ; "pause")]
    #[test_case(true, "Resume Caudra?" ; "resume")]
    fn a_held_enter_only_asks_and_yes_is_written_once(paused: bool, question: &str) {
        let nested = Nested::new();
        nested.change(nested.outer, |space| space.paused = paused);
        let (mut modal, _) = opened(&nested.state, nested.outer);
        let before = nested.revision();
        for _ in 0..3 {
            let asked = press(&mut modal, KeyCode::Enter);
            assert!(asked.contains(question), "{asked}");
        }
        let cancelled = press(&mut modal, KeyCode::Esc);
        assert!(!cancelled.contains(question), "{cancelled}");
        assert!(modal.is_open());
        assert_eq!(nested.revision(), before);

        press(&mut modal, KeyCode::Enter);
        for code in [YES, YES, KeyCode::Esc] {
            let _ = modal.handle_key(key_event(code));
        }
        let writing = draw(&mut modal);
        assert!(writing.contains(question), "{writing}");
        let written = settle(&mut modal);

        assert!(!written.contains(question), "{written}");
        assert!(!written.contains(&owner::sentence(&OwnerError::Stale)));
        assert_eq!(nested.is_paused(nested.outer), !paused);
        assert_eq!(nested.revision(), before + 1);
    }

    #[test]
    fn a_space_inside_a_paused_one_names_the_one_to_resume() {
        let nested = Nested::new();
        nested.change(nested.outer, |space| space.paused = true);
        let (mut modal, _) = opened(&nested.state, nested.inner);

        let drawn = press(&mut modal, KeyCode::Enter);

        assert!(drawn.contains("Resume Caudra."), "{drawn}");
        assert!(!drawn.contains(&asks_about(INNER)), "{drawn}");
    }

    #[test_case(|space| space.name = RENAMED.to_owned(), RENAMED, true ; "renamed")]
    #[test_case(|space| space.paused = true, OUTER, false ; "paused")]
    fn a_space_changed_meanwhile_is_shown_again_and_not_paused(
        change: fn(&mut Space),
        name: &str,
        still_asks: bool,
    ) {
        let nested = Nested::new();
        let (mut modal, _) = opened(&nested.state, nested.outer);
        press(&mut modal, KeyCode::Enter);
        nested.change(nested.outer, change);
        let changed = nested.revision();

        let drawn = press(&mut modal, YES);

        let refused = owner::sentence(&OwnerError::Stale);
        assert!(drawn.contains(&refused), "{drawn}");
        assert_eq!(drawn.contains(&asks_about(name)), still_asks, "{drawn}");
        assert_eq!(nested.revision(), changed);

        press(&mut modal, YES);

        assert!(nested.is_paused(nested.outer));
        assert_eq!(nested.revision(), changed + u64::from(still_asks));
    }

    #[test]
    fn a_managed_machine_says_where_to_change_it() {
        let folder = private_tempdir();
        let state = StateDir::from_path(folder.path().to_path_buf());
        let database = SessionDatabase::open_state(&state).unwrap();
        let hub = HubTree {
            tree: database.spaces().tree().unwrap(),
            ..HubTree::default()
        };
        database.spaces().install(HUB, &hub).unwrap();
        let (mut modal, _) = opened(&state, GENERAL);
        press(&mut modal, KeyCode::Enter);
        let before = database.spaces().revision().unwrap();

        let drawn = press(&mut modal, YES);

        let refused = owner::sentence(&SpaceError::Managed);
        assert!(drawn.contains(&refused), "{drawn}");
        assert_eq!(database.spaces().revision().unwrap(), before);
    }
}
