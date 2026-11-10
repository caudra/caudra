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
        let marked = self
            .last_pointer
            .map_or(PointerShape::Default, |at| self.pointer_map.at(at));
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
    use caudra_workbench::PointerShape;
    use crossterm::event::MouseEventKind;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;
    use test_case::test_case;

    use super::super::tests::{mouse_event, test_app};
    use crate::app::App;

    const WRONG_SHAPE: &str = "the pointer took the wrong shape";
    const WORD_MISSING: &str = "the word under test was not drawn";
    const WIDTH: u16 = 80;
    const HEIGHT: u16 = 24;
    const PROSE: &str = "plainspoken";
    const LINK_TEXT: &str = "linkdocs";
    const URL: &str = "https://example.com/docs";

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
        app.update(mouse_event(MouseEventKind::Moved, at.x, at.y));
        draw(app);
        app.pointer_shape()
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
}
