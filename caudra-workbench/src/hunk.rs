//! What a change's diff tab does with its keys: stage or discard the working
//! tree's hunk under the caret, or unstage the index's. Discarding asks first.
//!
//! Each runs on the UI thread, the way staging a whole file does. A hunk read
//! from a diff that no longer matches the file is refused, and the tab reads
//! the diff again rather than splicing it into text that moved.

use crossterm::event::KeyEvent;

use crate::editor::{Tab, TabKind};
use crate::scm::repo::{HunkAction, HunkEdit, HunkError};
use crate::{Ask, Choice, Confirm, Discarding, Workbench, WorkbenchAction, keys};

const HUNK_KEYS: [(keys::Bind, HunkAction); 3] = [
    (keys::STAGE_HUNK, HunkAction::Stage),
    (keys::UNSTAGE_HUNK, HunkAction::Unstage),
    (keys::REVERT_HUNK, HunkAction::Revert),
];
pub(crate) const OUTSIDE_HUNK: &str = "Move onto a hunk first";
pub(crate) const STAGED_DIFF: &str = "This diff shows staged changes, which can only be unstaged";
pub(crate) const WORKING_DIFF: &str =
    "This diff shows unstaged changes, which can be staged or discarded";
pub(crate) const HUNK_REREAD: &str =
    "The file changed since this diff was read, so the tab read it again. Try again";

impl Workbench {
    /// A key the active tab answers because it shows a change of the working
    /// tree or the index, or `None` when it does not or the key is not one of
    /// its own.
    pub(crate) fn hunk_key(&mut self, key: KeyEvent) -> Option<WorkbenchAction> {
        let tab = self.editor.active()?;
        let change = tab.change_diff()?;
        let (_, action) = HUNK_KEYS.iter().find(|(bind, _)| bind.matches(key))?;
        if !change.allows(*action) {
            self.flash = Some(match change.staged() {
                true => format!(
                    "{STAGED_DIFF}. {} unstages a hunk",
                    keys::UNSTAGE_HUNK.label
                ),
                false => format!(
                    "{WORKING_DIFF}. {} stages a hunk and {} discards it",
                    keys::STAGE_HUNK.label,
                    keys::REVERT_HUNK.label
                ),
            });
        } else if tab.hunk_at(tab.buffer.cursor().line).is_none() {
            self.flash = Some(OUTSIDE_HUNK.to_owned());
        } else if *action == HunkAction::Revert {
            self.discarding = self
                .editor
                .active()
                .map(|tab| tab.path.clone())
                .zip(self.caret_edit(HunkAction::Revert))
                .map(|(tab, (edit, near))| Discarding::Hunk { tab, edit, near });
            self.confirm = Some(Confirm {
                ask: Ask::RevertHunk,
                choice: Choice::Cancel,
            });
        } else if let Some((edit, near)) = self.caret_edit(*action) {
            self.apply_hunk(Some(self.editor.active_index()), &edit, near);
        }
        Some(WorkbenchAction::Consumed)
    }

    /// Discards the hunk the question showed, in the diff tab it was asked
    /// from wherever that tab is now.
    pub(crate) fn resolve_revert_hunk(&mut self, choice: Choice, discarding: Option<Discarding>) {
        let Some(Discarding::Hunk { tab, edit, near }) = discarding else {
            return;
        };
        if choice != Choice::Discard {
            return;
        }
        let index = self
            .editor
            .tabs()
            .iter()
            .position(|open| open.path == tab && open.kind() == TabKind::Diff);
        self.apply_hunk(index, &edit, near);
    }

    /// What `action` does to the hunk under the active tab's caret, and the
    /// hunk's index.
    fn caret_edit(&self, action: HunkAction) -> Option<(HunkEdit, usize)> {
        let tab = self.editor.active()?;
        let span = tab.hunk_at(tab.buffer.cursor().line)?;
        Some((tab.change_diff()?.edit(span, action), span.index))
    }

    /// Does `edit`, then reads the diff of the tab at `index` again with the
    /// caret on the hunk that took the place of hunk `near`.
    fn apply_hunk(&mut self, index: Option<usize>, edit: &HunkEdit, near: usize) {
        let reread = |workbench: &mut Self| {
            if let Some(index) = index {
                workbench.reread_change(index, near);
            }
        };
        match self.scm.apply_hunk(edit) {
            Ok(()) => {
                reread(self);
                if edit.action == HunkAction::Revert {
                    self.reload_tabs_for(&edit.path);
                }
                self.apply_marks();
            }
            Err(HunkError::Stale) => {
                reread(self);
                self.flash = Some(HUNK_REREAD.to_owned());
            }
            Err(error) => self.flash = Some(error.to_string()),
        }
    }

    /// Reads the change the tab at `index` shows again, and queues its syntax
    /// diff the way opening it did.
    fn reread_change(&mut self, index: usize, near: usize) {
        let Some(change) = self
            .editor
            .tabs()
            .get(index)
            .and_then(Tab::change_diff)
            .cloned()
        else {
            return;
        };
        let sides = match self.scm.change_sides(&change) {
            Ok(Some(sides)) => sides,
            Ok(None) => return,
            Err(error) => {
                self.flash = Some(error.to_string());
                return;
            }
        };
        let rendered = sides.line_unified(change.relative());
        let title = rendered.titled(change.title().to_owned());
        let reread = change.reread(&sides);
        let media = self.media_job(change.relative(), |scm| {
            scm.change_bytes(change.relative(), change.from(), change.staged())
        });
        let token =
            self.syntax_diffs
                .send(change.relative(), change.title().to_owned(), sides, media);
        if let Some(tab) = self.editor.tabs_mut().get_mut(index) {
            tab.reread_change(reread, title, rendered.rows, token, near);
        }
        self.follow_cursor();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::layout::Position;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{HUNK_REREAD, OUTSIDE_HUNK, STAGED_DIFF, WORKING_DIFF};
    use crate::merge::tests::git;
    use crate::scm::Section;
    use crate::scm::syntax_diffs::SyntaxDiffs;
    use crate::tests::{click, paint, press};
    use crate::{Ask, PointerShape, Workbench, WorkbenchStyles, keys};

    const FILE: &str = "file.txt";
    const BASE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\n19\n20\n";
    const EDITED: &str =
        "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\nnineteen\n20\n";
    const FIRST_ONLY: &str =
        "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\n19\n20\n";
    const SECOND_ONLY: &str =
        "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\nnineteen\n20\n";
    const MOVED: &str =
        "0\n1\ntwo\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\nnineteen\n20\n";
    const MOVED_LINE: &str = "0";
    /// The line of `EDITED` the second hunk changes.
    const SECOND_HUNK_LINE: usize = 19;
    const DISCARD_ANSWER: char = 'd';
    const CANCEL_ANSWER: char = 'c';
    const WIDTH: u16 = 140;
    const HEIGHT: u16 = 40;
    const NOT_STAGED: &str = "staging one hunk of two puts that hunk alone in the index";
    const NOT_UNSTAGED: &str = "unstaging one hunk of two takes that hunk alone out of the index";
    const NOT_ASKED: &str = "discarding a hunk asks first, and does only what the answer says";
    const NOT_NEXT: &str = "after a hunk moves, the caret is on the hunk that took its place";
    const NOT_REREAD: &str = "a hunk from a diff that moved is refused, and the diff read again";
    const NOT_REFUSED: &str = "a key the diff's side does not allow changes nothing and says why";
    const NOT_CLICKABLE: &str = "a hunk hint is a control, and a click on it acts";

    /// A repository whose `FILE` went from `BASE` to `EDITED` in two hunks,
    /// staged or not, with that side's diff open in a tab.
    fn changed(staged: bool) -> (TempDir, Workbench) {
        let tmp = TempDir::new().expect("a temporary directory");
        let dir = tmp.path();
        git(dir, &["init", "-q"]);
        fs::write(dir.join(FILE), BASE).expect("a file");
        git(dir, &["add", FILE]);
        git(dir, &["commit", "-q", "-m", FILE]);
        fs::write(dir.join(FILE), EDITED).expect("an edit");
        let section = match staged {
            true => {
                git(dir, &["add", FILE]);
                Section::Staged
            }
            false => Section::Unstaged,
        };
        let mut workbench = Workbench::new(WorkbenchStyles::default());
        workbench.syntax_diffs = SyntaxDiffs::manual();
        workbench.open(dir);
        workbench.handle_leader(press(keys::VIEW_SOURCE_CONTROL));
        workbench.scm.select(section, Some(0));
        paint(&mut workbench, WIDTH, HEIGHT);
        workbench.handle_key(press(keys::OPEN_DIFF));
        paint(&mut workbench, WIDTH, HEIGHT);
        (tmp, workbench)
    }

    fn index(dir: &Path) -> String {
        git(dir, &["show", &format!(":{FILE}")]) + "\n"
    }

    fn on_disk(dir: &Path) -> String {
        fs::read_to_string(dir.join(FILE)).expect("the file")
    }

    fn flash(workbench: &Workbench) -> &str {
        workbench.flash.as_deref().unwrap_or_default()
    }

    fn caret_on_second_hunk(workbench: &Workbench) -> bool {
        let tab = workbench.editor.active().expect(NOT_NEXT);
        tab.hunk_at(tab.buffer.cursor().line)
            .is_some_and(|span| span.after.contains(&SECOND_HUNK_LINE))
    }

    fn type_char(workbench: &mut Workbench, typed: char) {
        workbench.handle_key(KeyEvent::new(KeyCode::Char(typed), KeyModifiers::NONE));
    }

    #[test]
    fn staging_one_hunk_leaves_the_file_staged_and_unstaged() {
        let (tmp, mut workbench) = changed(false);

        workbench.handle_key(press(keys::STAGE_HUNK));

        assert_eq!(index(tmp.path()), FIRST_ONLY, "{NOT_STAGED}");
        assert_eq!(on_disk(tmp.path()), EDITED, "{NOT_STAGED}");
        assert_eq!(
            (
                workbench.scm.count(Section::Staged),
                workbench.scm.count(Section::Unstaged)
            ),
            (1, 1),
            "{NOT_STAGED}"
        );
        assert!(caret_on_second_hunk(&workbench), "{NOT_NEXT}");
    }

    #[test]
    fn unstaging_one_hunk_leaves_the_other_staged() {
        let (tmp, mut workbench) = changed(true);

        workbench.handle_key(press(keys::UNSTAGE_HUNK));

        assert_eq!(index(tmp.path()), SECOND_ONLY, "{NOT_UNSTAGED}");
        assert_eq!(on_disk(tmp.path()), EDITED, "{NOT_UNSTAGED}");
        assert_eq!(
            (
                workbench.scm.count(Section::Staged),
                workbench.scm.count(Section::Unstaged)
            ),
            (1, 1),
            "{NOT_UNSTAGED}"
        );
        assert!(caret_on_second_hunk(&workbench), "{NOT_NEXT}");
    }

    #[test_case(DISCARD_ANSWER, SECOND_ONLY ; "discard")]
    #[test_case(CANCEL_ANSWER, EDITED ; "cancel")]
    fn discarding_a_hunk_asks_first(answer: char, expected: &str) {
        let (tmp, mut workbench) = changed(false);

        workbench.handle_key(press(keys::REVERT_HUNK));
        assert_eq!(
            workbench.confirm.map(|confirm| confirm.ask),
            Some(Ask::RevertHunk),
            "{NOT_ASKED}"
        );
        assert_eq!(on_disk(tmp.path()), EDITED, "{NOT_ASKED}");
        type_char(&mut workbench, answer);

        assert!(workbench.confirm.is_none(), "{NOT_ASKED}");
        assert_eq!(on_disk(tmp.path()), expected, "{NOT_ASKED}");
        assert_eq!(index(tmp.path()), BASE, "{NOT_ASKED}");
    }

    #[test]
    fn a_hunk_question_discards_the_hunk_it_showed_after_another_tab_came_up() {
        let (tmp, mut workbench) = changed(false);
        workbench.handle_key(press(keys::REVERT_HUNK));
        workbench.open_file(&tmp.path().join(FILE).into(), None);

        type_char(&mut workbench, DISCARD_ANSWER);

        assert_eq!(on_disk(tmp.path()), SECOND_ONLY, "{NOT_ASKED}");
    }

    #[test]
    fn a_hunk_from_a_diff_that_moved_is_refused_and_the_diff_read_again() {
        let (tmp, mut workbench) = changed(false);
        fs::write(tmp.path().join(FILE), MOVED).expect("an edit");

        workbench.handle_key(press(keys::STAGE_HUNK));

        assert_eq!(flash(&workbench), HUNK_REREAD, "{NOT_REREAD}");
        assert_eq!(index(tmp.path()), BASE, "{NOT_REREAD}");
        let tab = workbench.editor.active().expect(NOT_REREAD);
        assert!(
            tab.diff_rows()
                .unwrap_or_default()
                .iter()
                .any(|row| row.text == MOVED_LINE),
            "{NOT_REREAD}"
        );
    }

    #[test_case(true, keys::STAGE_HUNK, STAGED_DIFF ; "stage on the index")]
    #[test_case(true, keys::REVERT_HUNK, STAGED_DIFF ; "discard on the index")]
    #[test_case(false, keys::UNSTAGE_HUNK, WORKING_DIFF ; "unstage on the working tree")]
    fn a_key_the_side_does_not_allow_says_why(staged: bool, bind: keys::Bind, why: &str) {
        let (tmp, mut workbench) = changed(staged);
        let expected = (index(tmp.path()), on_disk(tmp.path()));

        workbench.handle_key(press(bind));

        assert!(flash(&workbench).starts_with(why), "{NOT_REFUSED}");
        assert!(workbench.confirm.is_none(), "{NOT_REFUSED}");
        assert_eq!(
            (index(tmp.path()), on_disk(tmp.path())),
            expected,
            "{NOT_REFUSED}"
        );
    }

    #[test]
    fn a_key_outside_every_hunk_says_where_to_go() {
        let (tmp, mut workbench) = changed(false);
        workbench.handle_key(press(keys::STAGE_HUNK));
        workbench.handle_key(press(keys::STAGE_HUNK));
        assert_eq!(index(tmp.path()), EDITED, "{NOT_STAGED}");

        workbench.handle_key(press(keys::STAGE_HUNK));

        assert_eq!(flash(&workbench), OUTSIDE_HUNK, "{NOT_REFUSED}");
    }

    #[test]
    fn a_click_on_a_hunk_hint_acts() {
        let (tmp, mut workbench) = changed(false);
        let hint = workbench
            .hint_hits
            .iter()
            .find(|(_, bind)| *bind == keys::STAGE_HUNK)
            .map(|(rect, _)| *rect)
            .expect(NOT_CLICKABLE);

        assert_eq!(
            workbench.pointer_shape(Position::new(hint.x, hint.y)),
            PointerShape::Pointer,
            "{NOT_CLICKABLE}"
        );
        workbench.handle_mouse(click(hint.x, hint.y));

        assert_eq!(index(tmp.path()), FIRST_ONLY, "{NOT_CLICKABLE}");
    }
}
