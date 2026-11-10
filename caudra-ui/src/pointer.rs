//! Which mouse pointer each part of a frame asks for.
//!
//! Widgets mark the rects they draw while the frame is composed, the way
//! `caudra_grab` records scopes, so the shape under the pointer always matches
//! what is on screen. Later marks are drawn over earlier ones and win, and an
//! overlay masks whatever it covers so nothing under it shows through.

use std::cell::RefCell;
use std::mem;

use caudra_workbench::PointerShape;
use ratatui::layout::{Position, Rect};

thread_local! {
    static FRAME: RefCell<Vec<(Rect, PointerShape)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn begin_frame() {
    FRAME.with_borrow_mut(Vec::clear);
}

pub(crate) fn mark(area: Rect, shape: PointerShape) {
    if !area.is_empty() {
        FRAME.with_borrow_mut(|marks| marks.push((area, shape)));
    }
}

pub(crate) fn mark_all(areas: impl IntoIterator<Item = Rect>, shape: PointerShape) {
    for area in areas {
        mark(area, shape);
    }
}

/// Where the next mark goes, for [`mask`] to hide everything marked before it.
pub(crate) fn checkpoint() -> usize {
    FRAME.with_borrow(Vec::len)
}

/// Hides every mark made before `checkpoint` inside `area`, while the marks
/// made since, which belong to whatever covers `area`, still win.
pub(crate) fn mask(checkpoint: usize, area: Rect) {
    if !area.is_empty() {
        FRAME.with_borrow_mut(|marks| {
            marks.insert(checkpoint.min(marks.len()), (area, PointerShape::Default));
        });
    }
}

/// Draws an overlay that hides what it covers, returning the rect it took.
pub(crate) fn overlay(draw: impl FnOnce() -> Rect) -> Rect {
    let start = checkpoint();
    let area = draw();
    mask(start, area);
    area
}

pub(crate) fn finish_frame() -> PointerMap {
    PointerMap(FRAME.with_borrow_mut(mem::take))
}

/// The shapes one frame marked, newest last.
#[derive(Debug, Default)]
pub(crate) struct PointerMap(Vec<(Rect, PointerShape)>);

impl PointerMap {
    pub(crate) fn at(&self, at: Position) -> PointerShape {
        self.0
            .iter()
            .rev()
            .find(|(area, _)| area.contains(at))
            .map_or(PointerShape::Default, |&(_, shape)| shape)
    }
}

#[cfg(test)]
mod tests {
    use caudra_workbench::PointerShape;
    use ratatui::layout::{Position, Rect};
    use test_case::test_case;

    use super::{begin_frame, checkpoint, finish_frame, mark, mask, overlay};

    const WRONG_SHAPE: &str = "the pointer took the wrong shape";

    const PANEL: Rect = Rect::new(0, 0, 20, 10);
    const BUTTON: Rect = Rect::new(2, 2, 4, 1);
    const MODAL: Rect = Rect::new(1, 1, 10, 5);
    const ON_BUTTON: Position = Position::new(3, 2);
    const IN_MODAL: Position = Position::new(8, 4);
    const OUTSIDE_MODAL: Position = Position::new(15, 8);
    const NOWHERE: Position = Position::new(40, 40);

    #[test_case(ON_BUTTON, PointerShape::Pointer ; "the later mark wins where both cover")]
    #[test_case(OUTSIDE_MODAL, PointerShape::Text ; "the earlier mark holds where only it covers")]
    #[test_case(NOWHERE, PointerShape::Default ; "a cell nothing marked is the default")]
    fn the_newest_mark_under_the_pointer_wins(at: Position, expected: PointerShape) {
        begin_frame();
        mark(PANEL, PointerShape::Text);
        mark(BUTTON, PointerShape::Pointer);

        assert_eq!(finish_frame().at(at), expected, "{WRONG_SHAPE}");
    }

    #[test_case(IN_MODAL, PointerShape::Default ; "the overlay hides what was drawn under it")]
    #[test_case(ON_BUTTON, PointerShape::Grab ; "the overlay keeps its own marks")]
    #[test_case(OUTSIDE_MODAL, PointerShape::Text ; "outside the overlay the panel still shows")]
    fn a_mask_hides_only_what_came_before_it(at: Position, expected: PointerShape) {
        begin_frame();
        mark(PANEL, PointerShape::Text);
        let start = checkpoint();
        mark(BUTTON, PointerShape::Grab);
        mask(start, MODAL);

        assert_eq!(finish_frame().at(at), expected, "{WRONG_SHAPE}");
    }

    #[test]
    fn a_nested_overlay_masks_inside_its_parent() {
        begin_frame();
        mark(PANEL, PointerShape::Text);
        overlay(|| {
            mark(MODAL, PointerShape::Pointer);
            overlay(|| BUTTON);
            MODAL
        });
        let map = finish_frame();

        assert_eq!(map.at(ON_BUTTON), PointerShape::Default, "{WRONG_SHAPE}");
        assert_eq!(map.at(IN_MODAL), PointerShape::Pointer, "{WRONG_SHAPE}");
        assert_eq!(map.at(OUTSIDE_MODAL), PointerShape::Text, "{WRONG_SHAPE}");
    }

    #[test]
    fn a_new_frame_forgets_the_last() {
        begin_frame();
        mark(PANEL, PointerShape::Text);
        begin_frame();

        assert_eq!(
            finish_frame().at(ON_BUTTON),
            PointerShape::Default,
            "{WRONG_SHAPE}"
        );
    }
}
