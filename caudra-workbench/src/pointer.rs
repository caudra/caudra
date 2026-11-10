//! Telling one click from two, and what the pointer looks like over a cell.
//!
//! A terminal reports every press the same way, so a double click is only ever
//! two presses that landed on the same cell close enough together. The clock is
//! passed in rather than read here, which is what lets the window be tested
//! without sleeping through it.

use std::time::{Duration, Instant};

use ratatui::layout::Position;
use unicode_width::UnicodeWidthStr;

use crate::scm::Section;
use crate::{Drag, SidebarView, Stack, Workbench, view};

const MULTI_CLICK_WINDOW: Duration = Duration::from_millis(400);

/// The longest run this reports. Nothing in the workbench acts on a fourth
/// click, so a run that reaches it starts over rather than counting up forever.
const LONGEST_RUN: u8 = 3;

/// The mouse pointer a terminal draws over a cell, by the CSS cursor name the
/// OSC 22 pointer-shape protocol carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerShape {
    #[default]
    Default,
    Pointer,
    Text,
    EwResize,
    NsResize,
    Grab,
    Grabbing,
}

impl PointerShape {
    pub fn css_name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Pointer => "pointer",
            Self::Text => "text",
            Self::EwResize => "ew-resize",
            Self::NsResize => "ns-resize",
            Self::Grab => "grab",
            Self::Grabbing => "grabbing",
        }
    }
}

#[derive(Debug, Default)]
pub struct Clicks {
    last: Option<(Instant, (u16, u16))>,
    count: u8,
}

impl Clicks {
    /// How many presses in a row have landed on this cell, counting this one.
    /// A press elsewhere, or one that arrives too late, starts a fresh run.
    pub fn press(&mut self, at: (u16, u16), now: Instant) -> u8 {
        let continues = self.last.is_some_and(|(when, where_)| {
            where_ == at && now.duration_since(when) < MULTI_CLICK_WINDOW
        });
        self.count = match continues {
            true if self.count < LONGEST_RUN => self.count + 1,
            _ => 1,
        };
        self.last = Some((now, at));
        self.count
    }
}

impl PointerShape {
    fn pointer_if(clickable: bool) -> Self {
        match clickable {
            true => Self::Pointer,
            false => Self::Default,
        }
    }
}

impl Workbench {
    /// The shape a held drag keeps wherever the pointer wanders, or `None`
    /// while nothing is held.
    pub fn drag_shape(&self) -> Option<PointerShape> {
        if self.bars.all().any(|bar| bar.is_dragging()) {
            return Some(PointerShape::Default);
        }
        if self
            .editor
            .active()
            .is_some_and(|tab| tab.image.is_panning())
        {
            return Some(PointerShape::Grabbing);
        }
        match self.drag {
            Drag::Separator => Some(PointerShape::EwResize),
            Drag::Text => Some(PointerShape::Text),
            Drag::Section(stack, index) if self.section_above(stack, index).is_some() => {
                Some(PointerShape::NsResize)
            }
            Drag::Section(..) | Drag::Menu | Drag::None => None,
        }
    }

    /// The pointer over `at` as the last frame laid the workbench out: what a
    /// held drag keeps, else what a press there would do. Panels are asked
    /// first, so a menu over the text reads as the menu.
    pub fn pointer_shape(&self, at: Position) -> PointerShape {
        self.drag_shape()
            .unwrap_or_else(|| self.shape_at((at.x, at.y)))
    }

    /// Asked in the order [`Workbench::handle_mouse`] routes a press.
    fn shape_at(&self, at: (u16, u16)) -> PointerShape {
        let position = Position::from(at);
        if self.transfer_input_active() {
            let switches = self
                .switcher
                .iter()
                .any(|(rect, _)| rect.contains(position));
            return PointerShape::pointer_if(switches || self.hint_at(at).is_some());
        }
        if self.menu.is_some() || self.confirm.is_some() {
            return PointerShape::pointer_if(self.hint_at(at).is_some() || self.answers(at));
        }
        if self.bars.all().any(|bar| {
            bar.track()
                .is_some_and(|track| track.contains(position) || track.step_at(position).is_some())
        }) {
            return PointerShape::Default;
        }
        if self.focused_field().is_none()
            && self
                .editor
                .active()
                .is_some_and(|tab| tab.image.pans_at(position))
        {
            return PointerShape::Grab;
        }
        if self.hint_at(at).is_some() {
            return PointerShape::Pointer;
        }
        if self.palette.is_open() {
            let rows = self.panes.palette;
            return PointerShape::pointer_if(
                rows.contains(position)
                    && self.palette.scroll() + usize::from(at.1 - rows.y) < self.palette.len(),
            );
        }
        if self
            .panes
            .separator
            .is_some_and(|rect| rect.contains(position))
        {
            return PointerShape::EwResize;
        }
        if self.panes.tabs.contains(position) {
            return PointerShape::pointer_if(
                view::tab_at(&self.editor, at.0, self.panes.tabs).is_some(),
            );
        }
        if self.panes.header.contains(position) {
            let switches = self
                .switcher
                .iter()
                .any(|(rect, _)| rect.contains(position));
            let button = self.header_button().is_some_and(|label| {
                view::button_at(
                    at.0,
                    self.panes.header,
                    self.header_context().width(),
                    label,
                )
            });
            return PointerShape::pointer_if(switches || button);
        }
        if self.panes.toggles.contains(position) {
            return PointerShape::pointer_if(view::toggle_at(at.0, self.panes.toggles.x).is_some());
        }
        let sidebar = match self.sidebar {
            SidebarView::SourceControl => self.scm_shape(at),
            SidebarView::Explorer => self.explorer_shape(at),
            SidebarView::Search if self.panes.rows.contains(position) => {
                let row = self.search.scroll() + usize::from(at.1 - self.panes.rows.y);
                Some(PointerShape::pointer_if(row < self.search.rows().len()))
            }
            SidebarView::Search | SidebarView::Transfer => None,
        };
        if let Some(shape) = sidebar {
            return shape;
        }
        match self.panes.text.contains(position) {
            true => PointerShape::Text,
            false => PointerShape::Default,
        }
    }

    /// Whether `at` is on an answer of the dialog or an item of the menu,
    /// whichever stands over the panes.
    fn answers(&self, at: (u16, u16)) -> bool {
        if let Some(confirm) = self.confirm {
            let row = self.panes.confirm;
            return row.contains(at.into()) && view::confirm_at(at.0, row.x, confirm.ask).is_some();
        }
        let items = self.panes.menu;
        self.menu.as_ref().is_some_and(|menu| {
            items.contains(at.into()) && menu.action_at(usize::from(at.1 - items.y)).is_some()
        })
    }

    /// A header resizes the section above it where there is one to resize,
    /// and is otherwise its own section's fold handle.
    fn header_shape(&self, stack: Stack, index: usize) -> PointerShape {
        match self.section_above(stack, index) {
            Some(_) => PointerShape::NsResize,
            None => PointerShape::Pointer,
        }
    }

    fn scm_shape(&self, at: (u16, u16)) -> Option<PointerShape> {
        if let Some(index) = self.header_under(at) {
            let control = self.header_control(at, Section::ALL[index], index);
            return Some(match control {
                Some(_) => PointerShape::Pointer,
                None => self.header_shape(Stack::Scm, index),
            });
        }
        let (section, body) = self.section_under(at)?;
        let row = self.scm.scroll(section) + usize::from(at.1 - body.y);
        Some(PointerShape::pointer_if(row < self.scm.rows(section).len()))
    }

    fn explorer_shape(&self, at: (u16, u16)) -> Option<PointerShape> {
        if let Some(section) = self.explorer_header_under(at) {
            return Some(self.header_shape(Stack::Explorer, section.index()));
        }
        let (section, body) = self.explorer_body_under(at)?;
        let tree = self.explorer.tree(&self.tree, section);
        let row = tree.scroll() + usize::from(at.1 - body.y);
        Some(PointerShape::pointer_if(row < tree.rows().len()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use ratatui::layout::{Position, Rect};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{Clicks, MULTI_CLICK_WINDOW, PointerShape};
    use crate::tests::{click, drag, list_rows, paint, press, project, release, row_body};
    use crate::view::{self, TabPart};
    use crate::{Workbench, keys};

    const WRONG_RUN: &str = "the click run was not counted as expected";
    const CELL: (u16, u16) = (4, 9);
    const ELSEWHERE: (u16, u16) = (4, 10);
    const WRONG_SHAPE: &str = "the pointer took the wrong shape";
    const NOT_LAID_OUT: &str = "the frame did not lay out what the test points at";
    const PANEL_MISPLACED: &str = "the panel under test is not standing over the text";
    const OPENED_FILE: &str = "a.txt";
    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 20;

    #[derive(Debug, Clone, Copy)]
    enum Spot {
        Separator,
        Tab,
        Text,
        TreeRow,
        TreeAir,
    }

    #[derive(Debug, Clone, Copy)]
    enum Panel {
        Palette,
        Menu,
    }

    /// The project with one file open, painted once so the panes are laid out.
    fn opened() -> (TempDir, Workbench) {
        let (dir, mut workbench) = project();
        workbench.open_at(dir.path(), Path::new(OPENED_FILE), None);
        paint(&mut workbench, WIDTH, HEIGHT);
        (dir, workbench)
    }

    fn spot(workbench: &Workbench, spot: Spot) -> Position {
        let tree = list_rows(workbench);
        match spot {
            Spot::Separator => workbench.panes.separator.expect(NOT_LAID_OUT).as_position(),
            Spot::Tab => {
                let tabs = workbench.panes.tabs;
                let column = (tabs.x..tabs.right())
                    .find(|column| {
                        view::tab_at(&workbench.editor, *column, tabs)
                            .is_some_and(|hit| hit.part == TabPart::Body)
                    })
                    .expect(NOT_LAID_OUT);
                Position::new(column, tabs.y)
            }
            Spot::Text => workbench.panes.text.as_position(),
            Spot::TreeRow => Position::new(row_body(tree), tree.y),
            Spot::TreeAir => Position::new(row_body(tree), tree.bottom() - 1),
        }
    }

    /// Puts `panel` up and repaints, reporting the rows it lists.
    fn raise(workbench: &mut Workbench, panel: Panel) -> Rect {
        match panel {
            Panel::Palette => {
                workbench.handle_key(press(keys::QUICK_OPEN));
                paint(workbench, WIDTH, HEIGHT);
                workbench.panes.palette
            }
            Panel::Menu => {
                let tab = spot(workbench, Spot::Tab);
                workbench.open_menu_at((tab.x, tab.y));
                paint(workbench, WIDTH, HEIGHT);
                workbench.panes.menu
            }
        }
    }

    #[test_case(Spot::Separator, PointerShape::EwResize ; "the separator resizes")]
    #[test_case(Spot::Tab, PointerShape::Pointer ; "a tab is a control")]
    #[test_case(Spot::Text, PointerShape::Text ; "the buffer is text")]
    #[test_case(Spot::TreeRow, PointerShape::Pointer ; "a tree row is a control")]
    #[test_case(Spot::TreeAir, PointerShape::Default ; "the air under the tree is nothing")]
    fn the_pointer_follows_what_a_press_would_do(at: Spot, expected: PointerShape) {
        let (_dir, workbench) = opened();
        let at = spot(&workbench, at);

        assert_eq!(workbench.pointer_shape(at), expected, "{WRONG_SHAPE}");
    }

    #[test_case(Spot::Separator, Spot::Text, PointerShape::EwResize ; "a separator drag over the text")]
    #[test_case(Spot::Text, Spot::Tab, PointerShape::Text ; "a selection drag over the tabs")]
    fn a_held_drag_keeps_its_shape_wherever_it_wanders(
        from: Spot,
        to: Spot,
        expected: PointerShape,
    ) {
        let (_dir, mut workbench) = opened();
        let (from, to) = (spot(&workbench, from), spot(&workbench, to));

        workbench.handle_mouse(click(from.x, from.y));
        workbench.handle_mouse(drag(to.x, to.y));
        assert_eq!(workbench.drag_shape(), Some(expected), "{WRONG_SHAPE}");
        assert_eq!(workbench.pointer_shape(to), expected, "{WRONG_SHAPE}");

        workbench.handle_mouse(release(to.x, to.y));
        assert_eq!(workbench.drag_shape(), None, "{WRONG_SHAPE}");
    }

    #[test_case(Panel::Palette ; "the palette")]
    #[test_case(Panel::Menu ; "a context menu")]
    fn a_panel_over_the_text_answers_for_it(panel: Panel) {
        let (_dir, mut workbench) = opened();
        let rows = raise(&mut workbench, panel);
        let text = workbench.panes.text;
        let over = rows.intersection(text);
        let beside = Position::new(text.right() - 1, text.bottom() - 1);
        assert!(
            !over.is_empty() && !rows.contains(beside),
            "{PANEL_MISPLACED}"
        );

        assert_eq!(
            workbench.pointer_shape(over.as_position()),
            PointerShape::Pointer,
            "{WRONG_SHAPE}"
        );
        assert_eq!(
            workbench.pointer_shape(beside),
            PointerShape::Default,
            "{WRONG_SHAPE}"
        );
    }

    #[test_case(Duration::ZERO, CELL, 2 ; "a press on the same cell continues the run")]
    #[test_case(MULTI_CLICK_WINDOW, CELL, 1 ; "a press past the window starts over")]
    #[test_case(Duration::ZERO, ELSEWHERE, 1 ; "a press on another cell starts over")]
    fn a_second_press_continues_only_when_it_is_near_in_time_and_place(
        gap: Duration,
        second: (u16, u16),
        expected: u8,
    ) {
        let start = Instant::now();
        let mut clicks = Clicks::default();

        assert_eq!(clicks.press(CELL, start), 1, "{WRONG_RUN}");
        assert_eq!(clicks.press(second, start + gap), expected, "{WRONG_RUN}");
    }

    #[test]
    fn a_run_saturates_at_three_and_then_starts_over() {
        let start = Instant::now();
        let step = MULTI_CLICK_WINDOW / 2;
        let mut clicks = Clicks::default();

        let run: Vec<u8> = (0..5u32)
            .map(|press| clicks.press(CELL, start + step * press))
            .collect();

        assert_eq!(run, vec![1, 2, 3, 1, 2], "{WRONG_RUN}");
    }

    #[test]
    fn each_press_restarts_the_window_from_itself() {
        let start = Instant::now();
        let step = MULTI_CLICK_WINDOW * 3 / 4;
        let mut clicks = Clicks::default();

        clicks.press(CELL, start);

        assert_eq!(clicks.press(CELL, start + step), 2, "{WRONG_RUN}");
        assert_eq!(clicks.press(CELL, start + step * 2), 3, "{WRONG_RUN}");
    }
}
