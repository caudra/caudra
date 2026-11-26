//! What a session's todo list tells beside its state: the items around the
//! one the agent is on, and how far along the whole list is. The server's own
//! sessions, the terminals, the links and the event stream all tell it in
//! this one shape.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// The most items a summary lists.
pub const MAX_LIVE_TODOS: usize = 48;
/// The most characters an item's text keeps, its ellipsis included.
pub const MAX_TODO_CHARS: usize = 80;
/// How many items of the widest text fit in [`MAX_TODO_TEXT_BYTES`]: as many
/// as a summary once listed at most, so no channel carries more than then.
const WIDEST_TODOS: usize = 12;
/// The most bytes of item text a summary lists, counted as JSON writes them.
pub const MAX_TODO_TEXT_BYTES: usize = WIDEST_TODOS * MAX_TODO_CHARS * char::MAX_LEN_UTF8;
const ELLIPSIS: char = '…';
/// What JSON writes escaped, in two bytes, of a text [`one_line`] kept.
const JSON_ESCAPED: [char; 2] = ['"', '\\'];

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

/// At most [`MAX_LIVE_TODOS`] consecutive items of a todo list, their text at
/// most [`MAX_TODO_TEXT_BYTES`], placed so the focused one sits mid-window as
/// far as the list allows, and counts of the whole list.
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
        let (first, shown) = window(items.len(), focus.unwrap_or(0), |index| {
            let (text, status) = view(&items[index]);
            LiveTodo {
                text: one_line(text),
                status,
            }
        });
        Self {
            items: shown.into(),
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
        let mut bytes: usize = self.items.iter().map(|item| json_bytes(&item.text)).sum();
        while bytes > MAX_TODO_TEXT_BYTES
            && let Some(dropped) = self.drop_farthest()
        {
            bytes -= json_bytes(&dropped.text);
        }
        self
    }

    /// Leaves out the listed item farthest from the focus and returns it,
    /// `None` when none is left.
    pub fn drop_farthest(&mut self) -> Option<LiveTodo> {
        let last = self.first.saturating_add(self.items.len().checked_sub(1)?);
        let focus = self.focus.unwrap_or(self.first);
        if last.abs_diff(focus) >= focus.abs_diff(self.first) {
            self.items.pop()
        } else {
            self.first = self.first.saturating_add(1);
            Some(self.items.remove(0))
        }
    }
}

/// Where the window of a list of `len` items starts, and its items, read by
/// `line`. It grows out from `focus` one side, then the other, until it holds
/// [`MAX_LIVE_TODOS`] items, meets both ends of the list, or the next item's
/// text would pass [`MAX_TODO_TEXT_BYTES`].
fn window(
    len: usize,
    focus: usize,
    line: impl Fn(usize) -> LiveTodo,
) -> (usize, VecDeque<LiveTodo>) {
    if len == 0 {
        return (0, VecDeque::new());
    }
    let mut shown = VecDeque::from([line(focus)]);
    let mut first = focus;
    let mut bytes = json_bytes(&shown[0].text);
    let mut earlier_next = true;
    while shown.len() < MAX_LIVE_TODOS {
        let after = first + shown.len();
        let (has_earlier, has_later) = (first > 0, after < len);
        if !has_earlier && !has_later {
            break;
        }
        let earlier = has_earlier && (earlier_next || !has_later);
        let item = line(if earlier { first - 1 } else { after });
        bytes += json_bytes(&item.text);
        if bytes > MAX_TODO_TEXT_BYTES {
            break;
        }
        if earlier {
            first -= 1;
            shown.push_front(item);
        } else {
            shown.push_back(item);
        }
        earlier_next = !earlier;
    }
    (first, shown)
}

fn json_bytes(text: &str) -> usize {
    text.len() + text.matches(JSON_ESCAPED).count()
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

    use super::{
        ELLIPSIS, LiveTodo, MAX_LIVE_TODOS, MAX_TODO_CHARS, MAX_TODO_TEXT_BYTES, TodoState,
        TodoSummary, one_line,
    };

    const STEP: &str = "step";
    const MULTI_BYTE: &str = "é";
    const WIDEST: &str = "\u{1F600}";
    const QUOTE: &str = "\"";
    const JSON_QUOTES: usize = 2;
    const LONG_LIST: usize = MAX_LIVE_TODOS * 2 + 4;

    fn summary(states: &[TodoState]) -> TodoSummary {
        TodoSummary::of(states, |state| (STEP, *state))
    }

    fn written(text: &str) -> usize {
        serde_json::to_string(text).unwrap().len() - JSON_QUOTES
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

    fn focused(len: usize, focus: usize) -> Vec<TodoState> {
        let mut list = states(len, TodoState::Completed);
        list[focus] = TodoState::InProgress;
        list[focus + 1..].fill(TodoState::Pending);
        list
    }

    #[test_case(0, 0 ; "focus_at_the_start")]
    #[test_case(LONG_LIST / 2, LONG_LIST / 2 - MAX_LIVE_TODOS / 2 ; "focus_mid_list")]
    #[test_case(LONG_LIST - 1, LONG_LIST - MAX_LIVE_TODOS ; "focus_at_the_end")]
    fn the_window_holds_the_focus_mid_list(focus: usize, first: usize) {
        let told = summary(&focused(LONG_LIST, focus));

        assert_eq!((told.first, told.items.len()), (first, MAX_LIVE_TODOS));
        assert_eq!(told.items[focus - first].status, TodoState::InProgress);
    }

    #[test_case(WIDEST, 0 ; "widest_focus_at_the_start")]
    #[test_case(WIDEST, LONG_LIST / 2 ; "widest_focus_mid_list")]
    #[test_case(WIDEST, LONG_LIST - 1 ; "widest_focus_at_the_end")]
    #[test_case(QUOTE, LONG_LIST / 2 ; "escaped_focus_mid_list")]
    fn wide_texts_stop_the_window_at_the_byte_budget(unit: &str, focus: usize) {
        let wide = unit.repeat(MAX_TODO_CHARS);
        let items: Vec<(&str, TodoState)> = focused(LONG_LIST, focus)
            .into_iter()
            .map(|state| (wide.as_str(), state))
            .collect();

        let told = TodoSummary::of(&items, |(text, state)| (*text, *state));

        let listed: usize = told.items.iter().map(|item| written(&item.text)).sum();
        assert_eq!(told.items.len(), MAX_TODO_TEXT_BYTES / written(&wide));
        assert!(listed <= MAX_TODO_TEXT_BYTES, "{listed}");
        assert!((told.first..told.first + told.items.len()).contains(&focus));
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

    #[test_case(STEP ; "short_text")]
    #[test_case(&MULTI_BYTE.repeat(MAX_TODO_CHARS * 2) ; "multi_byte")]
    #[test_case(&WIDEST.repeat(MAX_TODO_CHARS * 2) ; "widest")]
    #[test_case(&QUOTE.repeat(MAX_TODO_CHARS * 2) ; "escaped")]
    fn a_peers_oversized_summary_is_bounded(text: &str) {
        let item = LiveTodo {
            text: text.to_owned(),
            status: TodoState::Pending,
        };
        let sent = TodoSummary {
            items: vec![item; MAX_LIVE_TODOS * 2],
            total: MAX_LIVE_TODOS * 2,
            focus: Some(MAX_LIVE_TODOS),
            ..TodoSummary::default()
        };

        let kept = sent.bounded();

        let cut = one_line(text);
        let listed = MAX_LIVE_TODOS.min(MAX_TODO_TEXT_BYTES / written(&cut));
        assert_eq!(kept.items.len(), listed);
        assert!(kept.items.iter().all(|item| item.text == cut));
        assert_eq!(kept.focus, Some(MAX_LIVE_TODOS - 1));
        assert_eq!(kept.first + listed, MAX_LIVE_TODOS);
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
