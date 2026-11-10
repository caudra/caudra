//! The bottom-stack panel listing the model's current todos.
//!
//! State is the latest `ToolOutput::TodoList` for this session, which is the
//! whole truth: `todo_write` has replace-all semantics, so there is nothing to
//! replay and a restored session paints from its last output alone.
//!
//! The panel shares `Ctrl+T` with the plan form. They never compete: the plan
//! form takes the key only when a plan is ready, and it is hidden otherwise.

use caudra_agent::types::{TodoItem, TodoStatus};
use caudra_grab::grab_scope;
use caudra_workbench::PointerShape;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::components::tooltip::{self, Tip, TipArea, TipKey};
use crate::components::{apply_scroll_delta, hover_style};
use crate::{pointer, theme};

const TITLE: &str = "Todos";
const TASK_LABEL: &str = "Task:";
const TASK_ID_LABEL: &str = "Task ID:";
const ELLIPSIS: &str = "…";
const TIP_HEADER: &str = "The steps the model keeps for its current work\nClick to hide the list";
const TIP_PROGRESS_OF: &str = " of ";
const TIP_PROGRESS_DONE: &str = " todo items done";

/// Beyond this the panel would crowd out the transcript; the list scrolls to
/// keep the in-progress item in view instead.
const MAX_VISIBLE_ROWS: usize = 8;

/// Header plus a trailing blank, matching the queue panel's grid.
const CHROME_ROWS: u16 = 2;

/// The panel is the user's to open. The model supplies rows and nothing more:
/// neither a new list nor a restored session may put it on screen, so a box
/// the model ticks can never take rows from the transcript.
/// [`TodoPanel::hint_label`] carries the count while it is closed, and only a
/// new session clears the flag.
#[derive(Default)]
pub struct TodoPanel {
    source: Option<(String, String)>,
    items: Vec<TodoItem>,
    revealed: bool,
    scroll: u16,
    /// Whether the viewport is tracking the first unfinished item. The wheel
    /// turns it off, a new list turns it back on: a reader who scrolled back
    /// to an earlier todo must not be yanked forward on the next repaint.
    follow_focus: bool,
    /// Where the panel and its header last drew. A wheel event needs the
    /// panel, a closing click needs the header.
    area: Rect,
    header: Rect,
    header_down: bool,
    header_hover: bool,
    /// Items drawn shorter than they are, for a tooltip with the whole text.
    cut_rows: Vec<TipArea>,
}

impl TodoPanel {
    /// Returns whether anything changed, so the caller can skip a repaint.
    #[cfg(test)]
    pub fn set_items(&mut self, items: Vec<TodoItem>) -> bool {
        if self.items == items {
            return false;
        }
        self.follow_focus = true;
        self.items = items;
        true
    }

    pub(crate) fn set_source(&mut self, task: Option<(&str, &str)>, items: &[TodoItem]) -> bool {
        let source_changed = self
            .source
            .as_ref()
            .map(|(id, name)| (id.as_str(), name.as_str()))
            != task;
        let items_changed = self.items != items;
        if !source_changed && !items_changed {
            return false;
        }
        if source_changed {
            self.source = task.map(|(id, name)| (id.to_owned(), name.to_owned()));
            self.scroll = 0;
        }
        if items_changed {
            self.items = items.to_vec();
        }
        self.follow_focus = true;
        self.clear_pointer_state();
        true
    }

    pub fn reset(&mut self) {
        self.source = None;
        self.items.clear();
        self.revealed = false;
        self.scroll = 0;
        self.follow_focus = true;
        self.clear_pointer_state();
    }

    fn clear_pointer_state(&mut self) {
        self.area = Rect::default();
        self.header = Rect::default();
        self.header_down = false;
        self.header_hover = false;
        self.cut_rows.clear();
    }

    pub fn is_visible(&self) -> bool {
        !self.items.is_empty() && self.revealed
    }

    /// Ignored when there is nothing to show, so the key stays available to
    /// whatever else wants it.
    pub fn toggle(&mut self) -> bool {
        if self.items.is_empty() {
            return false;
        }
        self.revealed = !self.revealed;
        true
    }

    pub fn height(&self) -> u16 {
        if !self.is_visible() {
            return 0;
        }
        self.items.len().min(MAX_VISIBLE_ROWS) as u16 + CHROME_ROWS
    }

    /// The counter shown next to the chord while the panel is closed, so
    /// progress stays readable without occupying rows. The composer draws it
    /// as the control the chord belongs to.
    pub fn hint_label(&self) -> Option<String> {
        if self.items.is_empty() || self.revealed {
            return None;
        }
        let progress = format!("{}/{}", self.completed(), self.items.len());
        Some(match &self.source {
            Some((_, name)) => format!("{TASK_LABEL} {name} · {progress}"),
            None => progress,
        })
    }

    /// The closed panel's counter in words, for its tooltip.
    pub(crate) fn progress_tip(&self) -> String {
        self.source_tip(&format!(
            "{}{TIP_PROGRESS_OF}{}{TIP_PROGRESS_DONE}",
            self.completed(),
            self.items.len()
        ))
    }

    fn source_tip(&self, text: &str) -> String {
        match &self.source {
            Some((id, name)) => format!("{TASK_LABEL} {name}\n{TASK_ID_LABEL} {id}\n{text}"),
            None => text.to_owned(),
        }
    }

    fn title(&self, width: usize) -> String {
        let progress = format!("{}/{}", self.completed(), self.items.len());
        let Some((_, name)) = &self.source else {
            return format!("{TITLE} · {progress}");
        };
        let prefix = format!("{TITLE} · {TASK_LABEL} ");
        let suffix = format!(" · {progress}");
        if width >= prefix.width() + ELLIPSIS.width() + suffix.width() {
            let name = truncate(name, width - prefix.width() - suffix.width());
            format!("{prefix}{name}{suffix}")
        } else if width >= suffix.width() {
            format!("{}{suffix}", truncate(&prefix, width - suffix.width()))
        } else {
            truncate(&progress, width)
        }
    }

    /// The header's close control, or the whole of an item drawn short.
    pub(crate) fn hover_tip(&self, pointer: Option<Position>) -> Option<Tip> {
        if !self.is_visible() {
            return None;
        }
        if self.header_hover {
            return Some(Tip::at(
                TipKey::TodoHeader,
                self.header,
                self.source_tip(TIP_HEADER),
            ));
        }
        tooltip::area_tip(&self.cut_rows, pointer)
    }

    fn completed(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == TodoStatus::Completed)
            .count()
    }

    /// The rows past `MAX_VISIBLE_ROWS` that only scrolling can reach.
    fn overflow(&self) -> usize {
        self.items.len().saturating_sub(MAX_VISIBLE_ROWS)
    }

    /// Keeps the first unfinished item on screen. Once work is underway that
    /// is the only row the user is actually watching, until they say otherwise
    /// by scrolling.
    fn viewport(&self) -> usize {
        if !self.follow_focus {
            return usize::from(self.scroll).min(self.overflow());
        }
        self.items
            .iter()
            .position(|i| i.status == TodoStatus::InProgress)
            .or_else(|| {
                self.items
                    .iter()
                    .position(|i| i.status == TodoStatus::Pending)
            })
            .unwrap_or(0)
            .saturating_sub(MAX_VISIBLE_ROWS / 2)
            .min(self.overflow())
    }

    /// True while the pointer is over the panel, so the wheel scrolls the list
    /// rather than the transcript behind it.
    pub fn contains(&self, pos: Position) -> bool {
        self.is_visible() && self.area.contains(pos)
    }

    pub fn clear_hover(&mut self) {
        self.header_hover = false;
    }

    pub fn scroll(&mut self, delta: i32) {
        // Taking over from the focus-following viewport has to start where the
        // reader can see, or the first notch jumps somewhere else entirely.
        if self.follow_focus {
            self.scroll = self.viewport() as u16;
            self.follow_focus = false;
        }
        self.scroll = apply_scroll_delta(self.scroll, delta).min(self.overflow() as u16);
    }

    /// The header doubles as the close control, so the panel can be put away
    /// without knowing about `Ctrl+T`. Rows are not targets: todos belong to
    /// the model, and there is no path back for a change made here.
    pub fn handle_mouse(&mut self, event: MouseEvent) -> bool {
        if !self.is_visible() {
            return false;
        }
        let hit = self.header.contains(Position::new(event.column, event.row));
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.header_down = hit;
                hit
            }
            // A drag that began on the header is the reader selecting its text.
            MouseEventKind::Drag(MouseButton::Left) => {
                self.header_down = false;
                false
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let pressed = std::mem::take(&mut self.header_down);
                if pressed && hit {
                    self.revealed = false;
                }
                pressed && hit
            }
            // Read on the next frame. The move itself is not the panel's to
            // consume: the transcript behind it still tracks its own hover.
            MouseEventKind::Moved => {
                self.header_hover = hit;
                false
            }
            _ => false,
        }
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) {
        if !self.is_visible() || area.width < 2 || area.height < 2 {
            self.clear_pointer_state();
            return;
        }
        grab_scope!("todo_panel", area);
        let t = theme::current();
        let left = if area.width >= 32 {
            3
        } else if area.width >= 16 {
            2
        } else {
            1
        };
        let right = u16::from(area.width >= 32);
        let content = Rect::new(
            area.x.saturating_add(left),
            area.y.saturating_add(1),
            area.width.saturating_sub(left.saturating_add(right)),
            area.height.saturating_sub(CHROME_ROWS),
        );
        let start = self.viewport();
        let end = (start + usize::from(content.height)).min(self.items.len());
        let title = self.title(usize::from(content.width));
        // The control is the title, not the blank cells after it: a click
        // target the reader cannot see is not one they can aim at.
        let header = Rect::new(
            content.x,
            area.y,
            title.width().min(usize::from(content.width)) as u16,
            1,
        );
        self.area = area;
        self.header = header;
        pointer::mark(header, PointerShape::Pointer);

        frame.render_widget(Block::default().style(t.panel_style()), area);
        for y in area.y..area.bottom() {
            if let Some(cell) = frame.buffer_mut().cell_mut((area.x, y)) {
                cell.set_char('┃').set_style(t.panel_border);
            }
        }
        frame.render_widget(
            Paragraph::new(Line::from(title)).style(hover_style(t.panel_title, self.header_hover)),
            header,
        );
        self.cut_rows.clear();
        let width = usize::from(content.width);
        let lines = self.items[start..end]
            .iter()
            .enumerate()
            .map(|(offset, item)| {
                let (line, cut) = row(item, width);
                if cut {
                    self.cut_rows.push(TipArea {
                        area: Rect::new(content.x, content.y + offset as u16, content.width, 1),
                        text: item.content.clone(),
                    });
                }
                line
            })
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(lines).style(Style::new().fg(t.foreground)),
            content,
        );
    }
}

/// The drawn row, and whether it had to be cut to fit.
fn row(item: &TodoItem, width: usize) -> (Line<'static>, bool) {
    let t = theme::current();
    let style = match item.status {
        TodoStatus::Completed => t.todo_completed,
        TodoStatus::InProgress => t.todo_in_progress,
        TodoStatus::Pending => t.todo_pending,
        TodoStatus::Cancelled => t.todo_cancelled,
    };
    let marker = item.status.marker();
    let text = format!("{marker} {}", item.content);
    let cut = text.width() > width;
    (Line::from(Span::styled(truncate(&text, width), style)), cut)
}

fn truncate(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.width() <= width {
        return text.to_owned();
    }
    let budget = width.saturating_sub(ELLIPSIS.width());
    let mut out = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let w = grapheme.width();
        if used + w > budget {
            break;
        }
        used += w;
        out.push_str(grapheme);
    }
    out.push_str(ELLIPSIS);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;
    use test_case::test_case;

    const OPENED_UNASKED: &str = "only the user may open the todo panel";
    const HINT_STALE: &str = "the hint row must track the list while the panel is closed";
    const PROGRESS: &str = "1/2";
    const WIDE: u16 = 40;
    const TASK_ID: &str = "task-first";
    const OTHER_TASK_ID: &str = "task-second";
    const TASK_NAME: &str = "Review";
    const UNICODE_TASK_NAME: &str = "調査 e\u{301} 👩‍💻 長いタスク名を最後まで表示する";
    const LONG_ITEM: &str = "A todo item long enough to require a tooltip in this panel";
    const TASK_PROGRESS: &str = "Task: Review · 1/2";
    const TASK_HEADER: &str = "Todos · Task: Review · 1/2";

    fn todo(content: &str, status: TodoStatus) -> TodoItem {
        TodoItem {
            content: content.into(),
            status,
            priority: caudra_agent::types::TodoPriority::Medium,
        }
    }

    fn items(statuses: &[TodoStatus]) -> Vec<TodoItem> {
        statuses
            .iter()
            .enumerate()
            .map(|(i, s)| todo(&format!("task {i}"), *s))
            .collect()
    }

    /// Opened, the way the user would: the panel never opens itself.
    fn panel(statuses: &[TodoStatus]) -> TodoPanel {
        let mut panel = TodoPanel::default();
        panel.set_items(items(statuses));
        panel.toggle();
        panel
    }

    fn render(panel: &mut TodoPanel, width: u16) -> String {
        let height = panel.height().max(1);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| panel.view(frame, Rect::new(0, 0, width, height)))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer.cell((x, y)).unwrap().symbol().to_owned())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test_case(0, 0 ; "empty list takes no rows")]
    #[test_case(1, 3 ; "one item plus chrome")]
    #[test_case(8, 10 ; "at the cap")]
    #[test_case(40, 10 ; "beyond the cap it stops growing")]
    fn height_is_bounded(count: usize, expected: u16) {
        let panel = panel(&vec![TodoStatus::Pending; count]);
        assert_eq!(panel.height(), expected);
    }

    /// The regression the default guards against: rows nobody asked for,
    /// taken from the transcript by the first `todo_write`.
    #[test]
    fn the_panel_starts_hidden() {
        let mut panel = TodoPanel::default();
        panel.set_items(items(&[TodoStatus::InProgress]));

        assert!(!panel.is_visible(), "{OPENED_UNASKED}");
        assert_eq!(panel.height(), 0);
        assert!(panel.hint_label().is_some(), "the list is still reachable");
    }

    #[test]
    fn a_closed_panel_takes_no_rows_but_keeps_its_items() {
        let mut panel = panel(&[TodoStatus::Pending]);
        assert!(panel.toggle());
        assert_eq!(panel.height(), 0);
        assert!(panel.hint_label().is_some(), "the list is still there");
    }

    #[test]
    fn toggling_an_empty_panel_does_nothing() {
        let mut panel = TodoPanel::default();
        assert!(!panel.toggle());
        assert!(!panel.is_visible());
    }

    /// Opening is the user's alone, and the model does not get to do it by
    /// ticking a box. The panel used to open on the first list and reopen on
    /// every update, which put it on screen mid-task.
    #[test_case(&[TodoStatus::Pending] ; "the same list again")]
    #[test_case(&[TodoStatus::InProgress, TodoStatus::Pending] ; "a longer list")]
    fn updating_the_list_never_opens_the_panel(statuses: &[TodoStatus]) {
        let mut panel = TodoPanel::default();
        panel.set_items(items(&[TodoStatus::Pending]));

        panel.set_items(items(statuses));

        assert!(!panel.is_visible(), "{OPENED_UNASKED}");
    }

    /// Closed is not gone: the count keeps moving in the hint row, so the
    /// panel is worth opening and can be found again.
    #[test]
    fn a_closed_panel_still_reports_progress() {
        let mut panel = panel(&[TodoStatus::Pending, TodoStatus::Pending]);
        panel.toggle();

        panel.set_items(vec![
            todo("a", TodoStatus::Completed),
            todo("b", TodoStatus::InProgress),
        ]);

        assert_eq!(
            panel.hint_label().as_deref(),
            Some(PROGRESS),
            "{HINT_STALE}"
        );
    }

    /// A new session starts clean, which means closed: the list a restore
    /// replays must not bring the panel back with it.
    #[test]
    fn a_reset_closes_an_open_panel() {
        let mut panel = panel(&[TodoStatus::Pending]);
        assert!(panel.is_visible());

        panel.reset();
        panel.set_items(items(&[TodoStatus::InProgress]));

        assert!(!panel.is_visible(), "{OPENED_UNASKED}");
    }

    #[test]
    fn an_identical_list_is_not_a_change() {
        let mut panel = panel(&[TodoStatus::Pending]);
        let same = vec![todo("task 0", TodoStatus::Pending)];
        assert!(!panel.set_items(same));
    }

    #[test_case(false ; "unchanged source keeps pointer and viewport")]
    #[test_case(true ; "same name and items with different id resets state")]
    fn source_identity_controls_viewport_and_pointer_state(change_id: bool) {
        let todos = vec![todo(LONG_ITEM, TodoStatus::Pending); MAX_VISIBLE_ROWS * 2];
        let mut panel = TodoPanel::default();
        assert!(panel.set_source(Some((TASK_ID, TASK_NAME)), &todos));
        assert!(panel.toggle());
        panel.scroll(-1);
        let _ = render(&mut panel, WIDE);
        let area = panel.area;
        let header = panel.header;
        let pointer = Position::new(header.x, header.y);
        let cut_rows = panel.cut_rows.clone();
        assert!(!cut_rows.is_empty());
        move_to(&mut panel, pointer);
        assert!(panel.handle_mouse(mouse_at(MouseEventKind::Down(MouseButton::Left), pointer)));

        let id = if change_id { OTHER_TASK_ID } else { TASK_ID };
        assert_eq!(panel.set_source(Some((id, TASK_NAME)), &todos), change_id);
        assert!(panel.is_visible());
        if change_id {
            assert_eq!(panel.scroll, 0);
            assert!(panel.follow_focus);
            assert_eq!(panel.area, Rect::default());
            assert_eq!(panel.header, Rect::default());
            assert!(!panel.header_hover);
            assert!(!panel.header_down);
            assert!(panel.cut_rows.is_empty());
            assert!(!panel.contains(pointer));
            assert!(panel.hover_tip(Some(pointer)).is_none());
        } else {
            assert_eq!(panel.scroll, 1);
            assert!(!panel.follow_focus);
            assert_eq!(panel.area, area);
            assert_eq!(panel.header, header);
            assert!(panel.header_hover);
            assert!(panel.header_down);
            assert_eq!(panel.cut_rows, cut_rows);
        }
        let _ = render(&mut panel, WIDE);
        assert_eq!(
            panel.handle_mouse(mouse_at(MouseEventKind::Up(MouseButton::Left), pointer)),
            !change_id
        );
        if change_id {
            assert!(panel.is_visible());
            assert!(click_at(&mut panel, pointer));
        }
        assert!(!panel.is_visible());
    }

    #[test_case(false ; "closed stays closed")]
    #[test_case(true ; "open stays open")]
    fn switching_sources_preserves_revealed_through_empty_lists(revealed: bool) {
        let todos = items(&[TodoStatus::Completed, TodoStatus::Pending]);
        let mut panel = TodoPanel::default();
        assert!(panel.set_source(None, &todos));
        if revealed {
            assert!(panel.toggle());
        }
        for source in [
            Some((TASK_ID, TASK_NAME)),
            Some((OTHER_TASK_ID, TASK_NAME)),
            None,
        ] {
            assert!(panel.set_source(source, &todos));
            assert_eq!(panel.is_visible(), revealed);
            assert_eq!(panel.hint_label().is_some(), !revealed);
            assert!(panel.set_source(source, &[]));
            assert!(!panel.is_visible());
            assert_eq!(panel.height(), 0);
            assert!(panel.hint_label().is_none());
            assert!(!panel.toggle());
            assert_eq!(panel.revealed, revealed);
            assert!(!panel.set_source(source, &[]));
        }
        assert!(panel.set_source(None, &todos));
        assert_eq!(panel.is_visible(), revealed);
        if !revealed {
            assert_eq!(panel.hint_label().as_deref(), Some(PROGRESS));
        }
    }

    #[test]
    fn resetting_a_task_source_clears_identity_and_revealed() {
        let todos = items(&[TodoStatus::Completed, TodoStatus::Pending]);
        let mut panel = TodoPanel::default();
        panel.set_source(Some((TASK_ID, TASK_NAME)), &todos);
        panel.toggle();
        let _ = render(&mut panel, WIDE);
        panel.reset();
        assert!(panel.source.is_none());
        assert!(!panel.revealed);
        assert!(!panel.set_source(None, &[]));
        panel.set_source(None, &todos);
        assert_eq!(panel.hint_label().as_deref(), Some(PROGRESS));
        assert!(!panel.progress_tip().contains(TASK_ID));
    }

    #[test]
    fn task_header_and_closed_hint_name_the_source() {
        let mut panel = TodoPanel::default();
        panel.set_source(
            Some((TASK_ID, TASK_NAME)),
            &items(&[TodoStatus::Completed, TodoStatus::Pending]),
        );
        assert_eq!(panel.hint_label().as_deref(), Some(TASK_PROGRESS));
        panel.toggle();
        assert!(render(&mut panel, WIDE).contains(TASK_HEADER));
        assert_eq!(usize::from(panel.header.width), TASK_HEADER.width());
        let beside = Position::new(panel.header.right(), panel.header.y);
        assert!(!click_at(&mut panel, beside));
        assert!(panel.is_visible());
        let inside = Position::new(panel.header.x, panel.header.y);
        assert!(click_at(&mut panel, inside));
        assert_eq!(panel.hint_label().as_deref(), Some(TASK_PROGRESS));
    }

    #[test_case(0 ; "no header space")]
    #[test_case(3 ; "only progress fits")]
    #[test_case(12 ; "abbreviated title")]
    #[test_case(23 ; "wide graphemes")]
    #[test_case(27 ; "combining and emoji graphemes")]
    fn a_narrow_task_header_preserves_progress(width: usize) {
        let mut panel = TodoPanel::default();
        panel.set_source(
            Some((TASK_ID, UNICODE_TASK_NAME)),
            &items(&[TodoStatus::Completed, TodoStatus::Pending]),
        );
        let title = panel.title(width);
        assert!(title.width() <= width, "{title}");
        if width >= PROGRESS.width() {
            assert!(title.ends_with(PROGRESS), "{title}");
        }
        panel.toggle();
        let screen = render(&mut panel, WIDE);
        assert!(screen.lines().next().unwrap().contains(PROGRESS));
        assert!(screen.contains(ELLIPSIS));
        let pointer = Position::new(panel.header.x, panel.header.y);
        move_to(&mut panel, pointer);
        let tip = panel.hover_tip(Some(pointer)).unwrap();
        assert!(tip.text.contains(UNICODE_TASK_NAME));
        assert!(tip.text.contains(TASK_ID));
        assert!(tip.text.contains(TIP_HEADER));
        let progress_tip = panel.progress_tip();
        assert!(progress_tip.contains(UNICODE_TASK_NAME));
        assert!(progress_tip.contains(TASK_ID));
        assert!(progress_tip.contains(&format!("1{TIP_PROGRESS_OF}2{TIP_PROGRESS_DONE}")));
    }

    #[test_case("e\u{301}abc", 2, "e\u{301}…" ; "combining marks stay attached")]
    #[test_case("👩‍💻abc", 3, "👩‍💻…" ; "joined emoji stays intact")]
    #[test_case("調査abc", 2, "…" ; "wide character cannot consume ellipsis space")]
    #[test_case("abc", 0, "" ; "no space means no ellipsis")]
    fn truncation_preserves_graphemes(text: &str, width: usize, expected: &str) {
        assert_eq!(truncate(text, width), expected);
    }

    #[test]
    fn the_hint_appears_only_while_closed() {
        let mut panel = TodoPanel::default();
        panel.set_items(items(&[TodoStatus::Completed, TodoStatus::Pending]));
        assert_eq!(
            panel.hint_label().as_deref(),
            Some(PROGRESS),
            "{HINT_STALE}"
        );

        panel.toggle();
        assert!(panel.hint_label().is_none(), "an open panel needs no hint");

        panel.toggle();
        assert!(panel.hint_label().is_some(), "{HINT_STALE}");
    }

    #[test]
    fn the_header_counts_completed_items() {
        let mut panel = panel(&[
            TodoStatus::Completed,
            TodoStatus::Completed,
            TodoStatus::Pending,
        ]);
        assert!(render(&mut panel, WIDE).contains("Todos · 2/3"));
    }

    #[test]
    fn every_status_renders_its_marker() {
        let mut panel = panel(&[
            TodoStatus::Completed,
            TodoStatus::InProgress,
            TodoStatus::Pending,
            TodoStatus::Cancelled,
        ]);
        let screen = render(&mut panel, WIDE);
        for status in [
            TodoStatus::Completed,
            TodoStatus::InProgress,
            TodoStatus::Pending,
            TodoStatus::Cancelled,
        ] {
            assert!(screen.contains(status.marker()), "{status:?}\n{screen}");
        }
    }

    #[test]
    fn a_long_item_is_truncated_to_the_panel_width() {
        let mut panel = TodoPanel::default();
        panel.set_items(vec![todo(&"x".repeat(200), TodoStatus::Pending)]);
        panel.toggle();
        let screen = render(&mut panel, WIDE);
        assert!(screen.contains(ELLIPSIS), "{screen}");
        assert!(screen.lines().all(|l| l.width() <= WIDE as usize));
    }

    /// The row being worked on is the one the user is watching, so it must
    /// survive a list longer than the panel.
    #[test]
    fn the_viewport_follows_the_in_progress_item() {
        let mut statuses = vec![TodoStatus::Completed; 20];
        statuses[15] = TodoStatus::InProgress;
        let mut panel = panel(&statuses);
        assert!(render(&mut panel, WIDE).contains("task 15"));
    }

    /// With nothing left to do there is no row to follow, so the list stays
    /// where it started rather than jumping to an arbitrary end.
    #[test]
    fn a_finished_list_shows_its_head() {
        let mut panel = panel(&[TodoStatus::Completed; 20]);
        let screen = render(&mut panel, WIDE);
        assert!(screen.contains("task 0"), "{screen}");
        assert!(!screen.contains("task 19"), "{screen}");
    }

    #[test]
    fn a_reset_panel_forgets_everything() {
        let mut panel = panel(&[TodoStatus::Pending]);
        panel.reset();
        assert_eq!(panel.height(), 0);
        assert!(panel.hint_label().is_none());
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    fn click(panel: &mut TodoPanel, column: u16, row: u16) -> bool {
        panel.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
        panel.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), column, row))
    }

    /// Rows past the cap were unreachable by any input before the wheel
    /// landed here: the viewport was derived and had nothing to override.
    #[test]
    fn the_wheel_reaches_rows_past_the_visible_cap() {
        let mut panel = panel(&[TodoStatus::Completed; 20]);
        let _ = render(&mut panel, WIDE);
        panel.scroll(-(MAX_VISIBLE_ROWS as i32));
        let screen = render(&mut panel, WIDE);
        assert!(screen.contains("task 8"), "{screen}");
        assert!(!screen.contains("task 0"), "{screen}");
    }

    /// Positive delta is `ScrollUp` everywhere else in the app, so it has to
    /// mean the same here.
    #[test]
    fn the_wheel_scrolls_up_on_a_positive_delta() {
        let mut panel = panel(&[TodoStatus::Completed; 20]);
        let _ = render(&mut panel, WIDE);
        panel.scroll(-4);
        panel.scroll(4);
        let screen = render(&mut panel, WIDE);
        assert!(screen.contains("task 0"), "{screen}");
    }

    /// A scrolled reader is looking at an earlier todo on purpose; the
    /// focus-following viewport must not drag them forward again.
    #[test]
    fn scrolling_stops_the_viewport_chasing_the_active_row() {
        let mut statuses = vec![TodoStatus::Completed; 20];
        statuses[15] = TodoStatus::InProgress;
        let mut panel = panel(&statuses);
        assert!(render(&mut panel, WIDE).contains("task 15"));
        panel.scroll(i32::from(u16::MAX));
        let screen = render(&mut panel, WIDE);
        assert!(screen.contains("task 0"), "{screen}");
    }

    /// A new list is new information, so the viewport goes back to tracking
    /// the active row even after the reader scrolled away.
    #[test]
    fn a_new_list_puts_the_viewport_back_on_the_active_row() {
        let mut statuses = vec![TodoStatus::Completed; 20];
        statuses[15] = TodoStatus::InProgress;
        let mut panel = panel(&statuses);
        let _ = render(&mut panel, WIDE);
        panel.scroll(i32::from(u16::MAX));
        statuses[16] = TodoStatus::InProgress;
        assert!(panel.set_items(items(&statuses)));
        assert!(render(&mut panel, WIDE).contains("task 15"));
    }

    #[test]
    fn clicking_the_header_closes_the_panel() {
        let mut panel = panel(&[TodoStatus::Pending]);
        let _ = render(&mut panel, WIDE);
        let header = panel.header;
        assert!(click(&mut panel, header.x, header.y));
        assert!(!panel.is_visible());
        assert!(panel.hint_label().is_some(), "the list is still reachable");
    }

    /// The press and release must land on the same control, or a drag that
    /// happens to end on the header would put the panel away.
    #[test]
    fn a_press_elsewhere_does_not_close_on_release_over_the_header() {
        let mut panel = panel(&[TodoStatus::Pending; 3]);
        let _ = render(&mut panel, WIDE);
        let header = panel.header;
        panel.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            header.x,
            header.y + 1,
        ));
        assert!(!panel.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            header.x,
            header.y
        )));
        assert!(panel.is_visible());
    }

    /// Dragging out of the header is the reader selecting its text.
    #[test]
    fn dragging_off_the_header_does_not_close() {
        let mut panel = panel(&[TodoStatus::Pending; 3]);
        let _ = render(&mut panel, WIDE);
        let header = panel.header;
        panel.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            header.x,
            header.y,
        ));
        panel.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            header.right(),
            header.y,
        ));
        assert!(!panel.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            header.x,
            header.y
        )));
        assert!(panel.is_visible());
    }

    /// Todos belong to the model; a click on one has nowhere to go.
    #[test]
    fn clicking_a_row_does_nothing() {
        let mut panel = panel(&[TodoStatus::Pending; 3]);
        let _ = render(&mut panel, WIDE);
        let header = panel.header;
        assert!(!click(&mut panel, header.x, header.y + 1));
        assert!(panel.is_visible());
    }

    /// A closed panel draws nothing, so it must not keep claiming the rows
    /// it used to occupy.
    #[test]
    fn a_closed_panel_owns_no_screen_area() {
        let mut panel = panel(&[TodoStatus::Pending]);
        let _ = render(&mut panel, WIDE);
        let inside = Position::new(panel.header.x, panel.header.y);
        assert!(panel.contains(inside));
        assert!(panel.toggle());
        let _ = render(&mut panel, WIDE);
        assert!(!panel.contains(inside));
    }
    const EXPECT_MARKED: &str = "the control under the pointer has to be marked";
    const EXPECT_UNMARKED: &str = "nothing else may be marked";

    fn reversed_cells(panel: &mut TodoPanel, width: u16) -> Vec<Position> {
        let height = panel.height().max(1);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| panel.view(frame, Rect::new(0, 0, width, height)))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .flat_map(|y| (0..width).map(move |x| Position::new(x, y)))
            .filter(|pos| {
                buffer
                    .cell((pos.x, pos.y))
                    .unwrap()
                    .modifier
                    .contains(Modifier::REVERSED)
            })
            .collect()
    }

    fn move_to(panel: &mut TodoPanel, pos: Position) -> bool {
        panel.handle_mouse(mouse_at(MouseEventKind::Moved, pos))
    }

    fn mouse_at(kind: MouseEventKind, pos: Position) -> MouseEvent {
        MouseEvent {
            kind,
            column: pos.x,
            row: pos.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    #[test]
    fn hovering_the_header_marks_it() {
        let mut panel = panel(&[TodoStatus::Pending, TodoStatus::Completed]);
        let _ = render(&mut panel, WIDE);
        assert!(
            reversed_cells(&mut panel, WIDE).is_empty(),
            "{EXPECT_UNMARKED}"
        );

        let header = panel.header;
        // A move is never the panel's to consume: the transcript behind it
        // still tracks its own hover.
        assert!(!move_to(&mut panel, Position::new(header.x, header.y)));
        let marked = reversed_cells(&mut panel, WIDE);
        assert!(!marked.is_empty(), "{EXPECT_MARKED}");
        assert!(
            marked.iter().all(|pos| header.contains(*pos)),
            "{EXPECT_UNMARKED}: {marked:?} outside {header:?}"
        );
    }

    /// The close control is the title, not the blank cells beside it: a
    /// target the reader cannot see is not one they can aim at.
    #[test]
    fn the_header_control_stops_at_its_title() {
        let mut panel = panel(&[TodoStatus::Pending]);
        let _ = render(&mut panel, WIDE);
        assert!(panel.header.width < WIDE);

        let beside = Position::new(panel.header.right(), panel.header.y);
        assert!(!move_to(&mut panel, beside));
        assert!(
            reversed_cells(&mut panel, WIDE).is_empty(),
            "{EXPECT_UNMARKED}"
        );
        assert!(
            !click_at(&mut panel, beside),
            "a blank cell is not the control"
        );
        assert!(panel.is_visible());
    }

    #[test]
    fn moving_off_the_header_unmarks_it() {
        let mut panel = panel(&[TodoStatus::Pending, TodoStatus::Completed]);
        let _ = render(&mut panel, WIDE);
        let header = panel.header;
        move_to(&mut panel, Position::new(header.x, header.y));
        assert!(
            !reversed_cells(&mut panel, WIDE).is_empty(),
            "{EXPECT_MARKED}"
        );

        move_to(&mut panel, Position::new(header.x, header.bottom()));
        assert!(
            reversed_cells(&mut panel, WIDE).is_empty(),
            "{EXPECT_UNMARKED}"
        );
    }

    fn click_at(panel: &mut TodoPanel, pos: Position) -> bool {
        panel.handle_mouse(mouse_at(MouseEventKind::Down(MouseButton::Left), pos));
        panel.handle_mouse(mouse_at(MouseEventKind::Up(MouseButton::Left), pos))
    }
}
