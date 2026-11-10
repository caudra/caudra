use caudra_workbench::PointerShape;

use super::App;

impl App {
    /// The pointer the terminal should draw now. A live drag decides first,
    /// since it keeps its shape wherever it wanders. Otherwise the last
    /// frame's marks decide, and text that answers a click reads as a control.
    pub(crate) fn pointer_shape(&self) -> PointerShape {
        if !self.ui_config.pointer_shapes {
            return PointerShape::Default;
        }
        if self.dragging_selection() {
            return PointerShape::Text;
        }
        if self.image_viewer.is_panning() {
            return PointerShape::Grabbing;
        }
        if let Some(shape) = self
            .workbench
            .is_open()
            .then(|| self.workbench.drag_shape())
            .flatten()
        {
            return shape;
        }
        let Some(at) = self.last_pointer else {
            return PointerShape::Default;
        };
        if self.pointer_map.on_workbench(at) {
            return self.workbench.pointer_shape(at);
        }
        let marked = self.pointer_map.at(at);
        match marked {
            PointerShape::Text if self.hover_is_clickable() => PointerShape::Pointer,
            shape => shape,
        }
    }

    fn hover_is_clickable(&self) -> bool {
        self.chats[self.active_chat].hover_is_clickable()
            || self.active_input_box().hover_is_clickable()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_workbench::PointerShape;
    use crossterm::event::MouseEventKind;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::{Position, Rect};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::tests::{mouse_event, test_app};
    use crate::app::App;
    use crate::components::help_modal::HelpTarget;
    use crate::components::status_bar::StatusBarHitTarget;
    use crate::theme;

    const WRONG_SHAPE: &str = "the pointer took the wrong shape";
    const WORD_MISSING: &str = "the word under test was not drawn";
    const CHIP_MISSING: &str = "the status bar did not draw the chip under test";
    const MODAL_MISSING: &str = "the modal does not cover the cell under test";
    const DRAFT: &str = "composerdraft";
    const LONG_TRANSCRIPT: usize = 60;
    const WIDTH: u16 = 80;
    const HEIGHT: u16 = 24;
    const PROSE: &str = "plainspoken";
    const LINK_TEXT: &str = "linkdocs";
    const URL: &str = "https://example.com/docs";
    const WORKBENCH_FILE: &str = "pointerfile.txt";
    const WORKBENCH_TEXT: &str = "benchprose";

    /// A transcript holding one prose word and one link, drawn once.
    fn transcript() -> App {
        let mut app = test_app();
        app.main_chat()
            .push_user_message(format!("{PROSE} [{LINK_TEXT}]({URL})"));
        draw(&mut app);
        app
    }

    fn draw(app: &mut App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal.draw(|frame| app.view(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..HEIGHT)
            .map(|y| (0..WIDTH).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    fn position_of(app: &mut App, word: &str) -> Position {
        let rows = draw(app);
        rows.iter()
            .enumerate()
            .find_map(|(row, text)| {
                let byte = text.find(word)?;
                let column = text[..byte].chars().count();
                Some(Position::new(column as u16, row as u16))
            })
            .expect(WORD_MISSING)
    }

    /// Moves the pointer onto `word` and redraws, the way the event loop
    /// paints after every input.
    fn shape_over(app: &mut App, word: &str) -> PointerShape {
        let at = position_of(app, word);
        shape_at(app, at)
    }

    fn shape_at(app: &mut App, at: Position) -> PointerShape {
        app.update(mouse_event(MouseEventKind::Moved, at.x, at.y));
        draw(app);
        app.pointer_shape()
    }

    fn status_chip(app: &mut App, target: StatusBarHitTarget) -> Position {
        draw(app);
        app.status_hits
            .iter()
            .find(|hit| hit.target == target)
            .expect(CHIP_MISSING)
            .area
            .as_position()
    }

    fn transcript_area(app: &App) -> Rect {
        let (msg_area, ..) = app.layout_geometry(Rect::new(0, 0, WIDTH, HEIGHT));
        msg_area
    }

    #[test_case(PROSE, PointerShape::Text ; "prose in the transcript reads as text")]
    #[test_case(LINK_TEXT, PointerShape::Pointer ; "a link in the transcript reads as a control")]
    fn the_pointer_follows_what_it_is_over(word: &str, expected: PointerShape) {
        let mut app = transcript();
        assert_eq!(shape_over(&mut app, word), expected, "{WRONG_SHAPE}");
    }

    #[test]
    fn the_pointer_is_the_default_before_the_mouse_moves() {
        let app = transcript();
        assert_eq!(app.pointer_shape(), PointerShape::Default, "{WRONG_SHAPE}");
    }

    #[test]
    fn pointer_shapes_switched_off_keep_the_default() {
        let mut app = transcript();
        app.ui_config.pointer_shapes = false;
        assert_eq!(
            shape_over(&mut app, LINK_TEXT),
            PointerShape::Default,
            "{WRONG_SHAPE}"
        );
    }

    #[test_case(StatusBarHitTarget::Model, PointerShape::Pointer ; "a chip that opens something is a control")]
    #[test_case(StatusBarHitTarget::Cwd, PointerShape::Default ; "a chip that only explains itself is not")]
    fn status_bar_chips_read_by_whether_they_click(
        target: StatusBarHitTarget,
        expected: PointerShape,
    ) {
        let mut app = test_app();
        let at = status_chip(&mut app, target);
        assert_eq!(shape_at(&mut app, at), expected, "{WRONG_SHAPE}");
    }

    #[test]
    fn a_modal_footer_hint_is_a_control() {
        let mut app = test_app();
        app.help_modal.toggle();
        draw(&mut app);
        let at = app.help_modal.footer_hit(HelpTarget::Close).as_position();
        assert_eq!(
            shape_at(&mut app, at),
            PointerShape::Pointer,
            "{WRONG_SHAPE}"
        );
    }

    #[test]
    fn a_modal_hides_the_text_cursor_of_the_transcript_under_it() {
        let mut app = transcript();
        let area = transcript_area(&app);
        let at = Position::new(area.x + area.width / 2, area.y + area.height / 2);
        assert_eq!(shape_at(&mut app, at), PointerShape::Text, "{WRONG_SHAPE}");

        app.help_modal.toggle();
        let covered = shape_at(&mut app, at);
        assert!(app.help_modal.contains(at), "{MODAL_MISSING}");
        assert_eq!(covered, PointerShape::Default, "{WRONG_SHAPE}");
    }

    #[test]
    fn a_list_picker_row_is_a_control() {
        let mut app = test_app();
        app.theme_picker.open();
        let current = theme::current_theme_name();
        assert_eq!(
            shape_over(&mut app, &current),
            PointerShape::Pointer,
            "{WRONG_SHAPE}"
        );
    }

    #[test]
    fn the_transcript_scrollbar_is_not_text() {
        let mut app = test_app();
        for index in 0..LONG_TRANSCRIPT {
            app.main_chat()
                .push_user_message(format!("{PROSE} {index}"));
        }
        let area = transcript_area(&app);
        let bar = Position::new(area.right() - 1, area.y + area.height / 2);
        assert_eq!(
            shape_at(&mut app, bar),
            PointerShape::Default,
            "{WRONG_SHAPE}"
        );
    }

    #[test]
    fn composer_text_reads_as_text() {
        let mut app = test_app();
        app.input_box.set_input(DRAFT.into());
        assert_eq!(
            shape_over(&mut app, DRAFT),
            PointerShape::Text,
            "{WRONG_SHAPE}"
        );
    }

    #[test_case(WORKBENCH_TEXT, PointerShape::Text ; "the workbench's text reads as text")]
    #[test_case(WORKBENCH_FILE, PointerShape::Pointer ; "a workbench tab is a control")]
    fn the_workbench_answers_for_its_own_cells(word: &str, expected: PointerShape) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(WORKBENCH_FILE);
        fs::write(&path, WORKBENCH_TEXT).unwrap();
        let mut app = test_app();
        app.workbench.open_at(dir.path(), &path, None);

        assert_eq!(shape_over(&mut app, word), expected, "{WRONG_SHAPE}");
    }
}
