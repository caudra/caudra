//! What a session's todo list tells beside its state: the items around the
//! one the agent is on, and how far along the whole list is. The server's own
//! sessions, the terminals, the links and the event stream all tell it in
//! this one shape.

use serde::{Deserialize, Serialize};

/// The most items a summary lists.
pub const MAX_LIVE_TODOS: usize = 12;
/// The most characters an item's text keeps, its ellipsis included.
pub const MAX_TODO_CHARS: usize = 80;
const ELLIPSIS: char = '…';

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoState {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

/// One item of the list, its text cut to [`MAX_TODO_CHARS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTodo {
    pub text: String,
    pub status: TodoState,
}

/// At most [`MAX_LIVE_TODOS`] consecutive items of a todo list, placed so the
/// focused one sits mid-window as far as the list allows, and counts of the
/// whole list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoSummary {
    pub items: Vec<LiveTodo>,
    /// Where `items` start in the whole list.
    pub first: usize,
    pub done: usize,
    pub total: usize,
    pub cancelled: usize,
    /// The item in progress, else the first pending one, as an index into the
    /// whole list. `None` once nothing is left to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<usize>,
}

impl TodoSummary {
    /// The summary of the whole list `items`, each read by `view` as its text
    /// and state.
    pub fn of<T>(items: &[T], view: impl Fn(&T) -> (&str, TodoState)) -> Self {
        let state = |item: &T| view(item).1;
        let count = |wanted: TodoState| items.iter().filter(|item| state(item) == wanted).count();
        let focus = items
            .iter()
            .position(|item| state(item) == TodoState::InProgress)
            .or_else(|| {
                items
                    .iter()
                    .position(|item| state(item) == TodoState::Pending)
            });
        let first = window_start(focus, items.len());
        Self {
            items: items[first..]
                .iter()
                .take(MAX_LIVE_TODOS)
                .map(|item| {
                    let (text, status) = view(item);
                    LiveTodo {
                        text: one_line(text),
                        status,
                    }
                })
                .collect(),
            first,
            done: count(TodoState::Completed),
            total: items.len(),
            cancelled: count(TodoState::Cancelled),
            focus,
        }
    }

    /// Held to the bounds [`Self::of`] keeps, as a summary a peer sent may not be.
    pub fn bounded(mut self) -> Self {
        self.items.truncate(MAX_LIVE_TODOS.min(self.total));
        self.first = self.first.min(self.total - self.items.len());
        self.focus = self.focus.and_then(|focus| {
            let last = self.items.len().checked_sub(1)?;
            Some(focus.clamp(self.first, self.first + last))
        });
        self.done = self.done.min(self.total);
        self.cancelled = self.cancelled.min(self.total - self.done);
        for item in &mut self.items {
            item.text = one_line(&item.text);
        }
        self
    }
}

/// The first item shown, so that `focus` sits mid-window as far as a list of
/// `len` items allows.
fn window_start(focus: Option<usize>, len: usize) -> usize {
    focus
        .unwrap_or(0)
        .saturating_sub(MAX_LIVE_TODOS / 2)
        .min(len.saturating_sub(MAX_LIVE_TODOS))
}

/// `text` on one line, its control characters turned to spaces, cut to its
/// first characters and an ellipsis when longer than [`MAX_TODO_CHARS`].
fn one_line(text: &str) -> String {
    let flat = |character: char| {
        if character.is_control() {
            ' '
        } else {
            character
        }
    };
    if text.chars().nth(MAX_TODO_CHARS).is_none() {
        return text.chars().map(flat).collect();
    }
    text.chars()
        .take(MAX_TODO_CHARS - 1)
        .map(flat)
        .chain([ELLIPSIS])
        .collect()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{ELLIPSIS, LiveTodo, MAX_LIVE_TODOS, MAX_TODO_CHARS, TodoState, TodoSummary};

    const STEP: &str = "step";
    const MULTI_BYTE: &str = "é";

    fn summary(states: &[TodoState]) -> TodoSummary {
        TodoSummary::of(states, |state| (STEP, *state))
    }

    fn states(count: usize, state: TodoState) -> Vec<TodoState> {
        vec![state; count]
    }

    #[test]
    fn counts_cover_the_whole_list_and_keep_cancelled_items() {
        let list = [
            TodoState::Completed,
            TodoState::Cancelled,
            TodoState::InProgress,
            TodoState::Pending,
        ];

        let told = summary(&list);

        assert_eq!(
            (told.done, told.cancelled, told.total, told.focus),
            (1, 1, 4, Some(2))
        );
        let shown: Vec<TodoState> = told.items.iter().map(|item| item.status).collect();
        assert_eq!(shown, list);
    }

    #[test_case(0, 0 ; "focus_at_the_start")]
    #[test_case(10, 4 ; "focus_mid_list")]
    #[test_case(29, 18 ; "focus_at_the_end")]
    fn the_window_holds_the_focus_mid_list(focus: usize, first: usize) {
        let mut list = states(30, TodoState::Completed);
        list[focus] = TodoState::InProgress;
        list[focus + 1..].fill(TodoState::Pending);

        let told = summary(&list);

        assert_eq!((told.first, told.items.len()), (first, MAX_LIVE_TODOS));
        assert_eq!(told.items[focus - first].status, TodoState::InProgress);
    }

    #[test]
    fn a_finished_list_shows_its_start_with_no_focus() {
        let told = summary(&states(MAX_LIVE_TODOS * 2, TodoState::Completed));

        assert_eq!((told.focus, told.first), (None, 0));
    }

    #[test]
    fn an_empty_list_is_a_summary_of_nothing() {
        assert_eq!(summary(&[]), TodoSummary::default());
    }

    #[test_case("x" ; "ascii")]
    #[test_case(MULTI_BYTE ; "multi_byte")]
    fn a_long_text_is_cut_on_a_character_with_an_ellipsis(unit: &str) {
        let long = unit.repeat(MAX_TODO_CHARS + 1);
        let exact = unit.repeat(MAX_TODO_CHARS);

        let told = TodoSummary::of(&[long.as_str(), exact.as_str()], |text| {
            (*text, TodoState::Pending)
        });

        let cut = &told.items[0].text;
        assert_eq!(cut.chars().count(), MAX_TODO_CHARS);
        assert_eq!(cut.chars().last(), Some(ELLIPSIS));
        assert!(cut.starts_with(&unit.repeat(MAX_TODO_CHARS - 1)));
        assert_eq!(told.items[1].text, exact);
    }

    #[test]
    fn a_text_is_told_on_one_line() {
        let told = TodoSummary::of(&["first\nsecond\tthird"], |text| {
            (*text, TodoState::Pending)
        });

        assert_eq!(told.items[0].text, "first second third");
    }

    #[test]
    fn a_peers_oversized_summary_is_bounded() {
        let item = LiveTodo {
            text: MULTI_BYTE.repeat(MAX_TODO_CHARS * 2),
            status: TodoState::Pending,
        };
        let sent = TodoSummary {
            items: vec![item; MAX_LIVE_TODOS * 2],
            total: MAX_LIVE_TODOS * 2,
            ..TodoSummary::default()
        };

        let kept = sent.bounded();

        assert_eq!(kept.items.len(), MAX_LIVE_TODOS);
        assert!(
            kept.items
                .iter()
                .all(|item| item.text.chars().count() == MAX_TODO_CHARS)
        );
    }

    #[test_case(0, None ; "empty_list")]
    #[test_case(2, Some(1) ; "window_exceeds_list")]
    #[test_case(usize::MAX, Some(usize::MAX - 1) ; "largest_index")]
    fn peer_indices_fit_the_told_list(total: usize, focus: Option<usize>) {
        let sent = TodoSummary {
            first: usize::MAX,
            focus: Some(usize::MAX),
            total,
            ..summary(&[TodoState::Pending; MAX_LIVE_TODOS])
        };
        let kept = sent.bounded();
        assert_eq!(kept.first + kept.items.len(), total);
        assert_eq!(kept.focus, focus);
    }
}
