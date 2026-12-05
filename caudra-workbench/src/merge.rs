//! What a conflict tab does with its keys: accept a side in the conflict the
//! caret is in, step between conflicts, and write the result back, which
//! stages it and ends the conflict.
//!
//! Resolving runs on the source control's write lane, one write at a time. It
//! refuses a conflict that moved since the tab read it, and the tab reads it
//! again rather than writing over what changed.

use crossterm::event::KeyEvent;

use crate::editor::Tab;
use crate::editor::buffer::Cursor;
use crate::menu::{Action as MenuAction, Menu};
use crate::scm::Write;
use crate::scm::conflict::{Accept, Resolver, UNRESOLVED};
use crate::scm::repo::{Change, Choice, Resolution, ResolveError};
use crate::{CONFLICT, Drag, Focus, Workbench, WorkbenchAction, WorkbenchPath, keys};

const ACCEPTS: [(keys::Bind, Accept); 3] = [
    (keys::ACCEPT_CURRENT, Accept::Current),
    (keys::ACCEPT_INCOMING, Accept::Incoming),
    (keys::ACCEPT_BOTH, Accept::Both),
];
pub(crate) const OUTSIDE_CONFLICT: &str = "Move into a conflict first";
pub(crate) const SETTLED_WHOLE: &str =
    "Git cannot merge this file line by line. Keep one side, or delete the file";
pub(crate) const STALE_RELOADED: &str =
    "The conflict changed on disk, so the tab read it again. Resolve it again";

impl Workbench {
    /// Opens `change`'s conflict as a tab, with the caret on its first
    /// conflict.
    pub(crate) fn open_conflict(&mut self, change: &Change, resolver: Resolver) {
        let title = self.change_title(change, CONFLICT);
        self.drag = Drag::None;
        self.editor.push(Tab::merge(
            &change.path,
            title,
            resolver,
            self.theme_generation,
        ));
        self.focus = Focus::Editor;
        self.step_conflict(true);
        self.reveal_active();
    }

    /// A key the active tab answers because it is a conflict, or `None` when
    /// it is not one or the key is not one of its own.
    pub(crate) fn merge_key(&mut self, key: KeyEvent) -> Option<WorkbenchAction> {
        let text = self.editor.active()?.resolver()?.is_text();
        if keys::MARK_RESOLVED.matches(key) {
            self.mark_resolved();
        } else if keys::NEXT_CONFLICT.matches(key) {
            self.step_conflict(true);
        } else if keys::PREVIOUS_CONFLICT.matches(key) {
            self.step_conflict(false);
        } else {
            let (_, accept) = ACCEPTS.iter().find(|(bind, _)| bind.matches(key))?;
            match text {
                true => self.accept(*accept),
                false => self.flash = Some(SETTLED_WHOLE.to_owned()),
            }
        }
        Some(WorkbenchAction::Consumed)
    }

    fn accept(&mut self, accept: Accept) {
        let Some(tab) = self.editor.active_mut() else {
            return;
        };
        match tab.conflict_at(tab.buffer.cursor().line) {
            Some(conflict) => tab.change_resolver(|resolver| resolver.accept(conflict, accept)),
            None => {
                self.flash = Some(format!(
                    "{OUTSIDE_CONFLICT}. {} goes to the next one",
                    keys::NEXT_CONFLICT.label
                ));
            }
        }
    }

    /// Puts the caret on the first row of the next or the previous conflict,
    /// wrapping around at either end.
    pub(crate) fn step_conflict(&mut self, forward: bool) {
        let Some(tab) = self.editor.active_mut() else {
            return;
        };
        let line = tab.buffer.cursor().line;
        let Some(rows) = tab.diff_rows() else {
            return;
        };
        let starts: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(index, row)| {
                row.conflict.is_some()
                    && index
                        .checked_sub(1)
                        .is_none_or(|above| rows[above].conflict != row.conflict)
            })
            .map(|(index, _)| index)
            .collect();
        let here = tab.conflict_at(line).and_then(|conflict| {
            starts
                .iter()
                .copied()
                .find(|start| rows[*start].conflict == Some(conflict))
        });
        let target = match forward {
            true => starts
                .iter()
                .find(|start| **start > line)
                .or(starts.first()),
            false => starts
                .iter()
                .rev()
                .find(|start| **start < here.unwrap_or(line))
                .or(starts.last()),
        };
        if let Some(&target) = target {
            tab.buffer.set_cursor(Cursor::new(target, 0), false);
            self.follow_cursor();
        }
    }

    /// Writes the result and stages it once every conflict took a side. A
    /// file that is not merged line by line asks how to settle it instead.
    fn mark_resolved(&mut self) {
        let index = self.editor.active_index();
        let Some(resolver) = self.editor.active().and_then(Tab::resolver) else {
            return;
        };
        if !resolver.is_text() {
            let text = self.panes.text;
            self.menu = Some(Menu::for_conflict((text.x, text.y), index));
            return;
        }
        match resolver.resolution() {
            Some(resolution) => self.resolve_tab(index, &resolution),
            None => {
                self.flash = Some(format!(
                    "{} still {UNRESOLVED}. Accept a side in each with {}, {}, or {}",
                    resolver.unresolved(),
                    keys::ACCEPT_CURRENT.label,
                    keys::ACCEPT_INCOMING.label,
                    keys::ACCEPT_BOTH.label,
                ));
            }
        }
    }

    /// What the chooser a whole-file conflict opens was answered with.
    pub(crate) fn settle_whole(&mut self, action: MenuAction, index: usize) {
        let choice = match action {
            MenuAction::KeepCurrent => Choice::Current,
            MenuAction::KeepIncoming => Choice::Incoming,
            MenuAction::DeleteFile => Choice::Delete,
            _ => return,
        };
        self.resolve_tab(index, &Resolution::Choice(choice));
    }

    /// Asks for the conflict the tab at `index` shows to be settled, which
    /// [`Self::land_resolution`] follows up once it is.
    fn resolve_tab(&mut self, index: usize, resolution: &Resolution) {
        let Some(tab) = self.editor.tabs().get(index) else {
            return;
        };
        let Some(resolver) = tab.resolver() else {
            return;
        };
        let write = Write::Resolve {
            tab: tab.path.clone(),
            relative: resolver.relative().to_owned(),
            resolution: resolution.clone(),
            expected: resolver.expected().clone(),
        };
        self.ask_write(write);
    }

    /// Follows up the conflict at `relative` the merge tab filed at `tab` settled. Done, the tab
    /// closes and the path moves to the staged changes. Refused as stale, the tab reads the
    /// conflict again and says so.
    pub(crate) fn land_resolution(
        &mut self,
        tab: &WorkbenchPath,
        relative: &str,
        result: Result<(), ResolveError>,
    ) {
        let shows = |open: &Tab| open.path == *tab && open.resolver().is_some();
        let index = self.editor.tabs().iter().position(shows);
        match result {
            Ok(()) => {
                if let Some(index) = index {
                    self.close_conflict(index);
                }
                self.reload_tabs_for(relative);
                self.apply_marks();
            }
            Err(ResolveError::Stale) => {
                if index.is_some() {
                    self.scm
                        .ask_conflict_reread(tab.clone(), relative.to_owned());
                    self.land_conflict();
                }
                self.flash = Some(STALE_RELOADED.to_owned());
            }
            Err(error) => self.flash = Some(error.to_string()),
        }
    }

    /// Reads `read`, a conflict read again, into the merge tab filed at `tab`
    /// while it is still one, or closes the tab when nothing is conflicted
    /// there anymore.
    pub(crate) fn land_conflict_reread(&mut self, tab: &WorkbenchPath, read: Option<Resolver>) {
        let shows = |open: &Tab| open.path == *tab && open.resolver().is_some();
        let Some(index) = self.editor.tabs().iter().position(shows) else {
            return;
        };
        match read {
            Some(resolver) => {
                if let Some(tab) = self.editor.tabs_mut().get_mut(index) {
                    tab.set_resolver(resolver);
                }
            }
            None => self.close_conflict(index),
        }
    }

    fn close_conflict(&mut self, index: usize) {
        self.editor.select(index);
        self.editor.close_active();
        self.reveal_active();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::{Command, Output};

    use caudra_files::scm::engine::{Checked, Engine};
    use ratatui::layout::Position;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{OUTSIDE_CONFLICT, SETTLED_WHOLE, STALE_RELOADED};
    use crate::editor::Tab;
    use crate::menu::{Action as MenuAction, Item, Target};
    use crate::scm::Section;
    use crate::scm::conflict::UNRESOLVED;
    use crate::scm::reads::ScmReads;
    use crate::scm::repo::Repo;
    use crate::tests::{click, paint, press};
    use crate::{Focus, PointerShape, Workbench, WorkbenchStyles, keys};

    const FILE: &str = "file.txt";
    const MAIN: &str = "main";
    const FEATURE: &str = "feature";
    const BASE: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
    const CURRENT: &str = "a\nb-current\nc\nd\ne\nf\ng\nh-current\ni\nj\n";
    const INCOMING: &str = "a\nb-incoming\nc\nd\ne-incoming\nf\ng\nh-incoming\ni\nj\n";
    const KEPT_CURRENT: &str = "a\nb-current\nc\nd\ne-incoming\nf\ng\nh-current\ni\nj\n";
    const KEPT_INCOMING: &str = "a\nb-incoming\nc\nd\ne-incoming\nf\ng\nh-incoming\ni\nj\n";
    const KEPT_BOTH: &str =
        "a\nb-current\nb-incoming\nc\nd\ne-incoming\nf\ng\nh-current\nh-incoming\ni\nj\n";
    const EDITED: &str = "edited by hand\n";
    const STAGED_EDIT: &str = "M  file.txt";
    /// `main` deleted the file, so taking its side leaves nothing to commit.
    const AS_HEAD: &str = "";
    const STAGED_ADDITION: &str = "A  file.txt";
    const TEST_AUTHOR: &str = "Workbench Test";
    const TEST_EMAIL: &str = "test@example.invalid";
    const TEST_DATE: &str = "1700000000 +0000";
    const NO_GLOBAL_CONFIG: &str = "no-global-gitconfig";
    const WIDTH: u16 = 140;
    const HEIGHT: u16 = 40;
    const DID_NOT_CONFLICT: &str = "the fixture merge was meant to stop on a conflict";
    const NOT_MERGE_TAB: &str = "a conflicted change opens as a merge tab on its first conflict";
    const WRONG_STEP: &str = "next and previous visit each conflict in turn, wrapping around";
    const NOT_RESOLVED: &str = "marking a merge resolved writes its result and stages it";
    const RESOLVED_EARLY: &str = "a conflict nothing was accepted in keeps the file conflicted";
    const NO_FLASH: &str = "the tab says why it did nothing";
    const NOT_RELOADED: &str = "a conflict that moved is read again rather than written over";
    const WRONG_CHOOSER: &str = "a file deleted on one side is settled from a chooser";
    const NOT_CLICKABLE: &str = "an accept hint is a control, and a click on it accepts";
    const OPENED_EARLY: &str = "a conflict must wait for its read to land";
    const REREAD_EARLY: &str = "a conflict read again must wait for its read to land";
    const NOT_DIFF: &str = "a change no longer conflicted when its read lands opens as a diff";
    const CLOSED_READ_OWED: &str = "closing the workbench stops the conflict read it asked for";
    const NOT_CLOSED: &str = "a merge tab closes once nothing is conflicted at its path";
    const REREAD_ELSEWHERE: &str = "a conflict read again lands only in the tab it was read for";
    /// A second conflicted file, listed after `FILE`.
    const OTHER: &str = "other.txt";
    /// Listed after [`FILE`].
    const LATER: &str = "later.txt";
    const OPENED_STALE: &str = "a read for an open the user moved on from opened anyway";

    fn run(dir: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", dir.join(NO_GLOBAL_CONFIG))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", TEST_AUTHOR)
            .env("GIT_AUTHOR_EMAIL", TEST_EMAIL)
            .env("GIT_COMMITTER_NAME", TEST_AUTHOR)
            .env("GIT_COMMITTER_EMAIL", TEST_EMAIL)
            .env("GIT_AUTHOR_DATE", TEST_DATE)
            .env("GIT_COMMITTER_DATE", TEST_DATE)
            .output()
            .expect("git runs")
    }

    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let output = run(dir, args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, files: &[&str], side: Option<&str>) {
        for file in files {
            match side {
                Some(text) => fs::write(dir.join(file), text).expect("a file"),
                None => fs::remove_file(dir.join(file)).expect("a deletion"),
            }
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", FILE]);
    }

    /// `main` made `current` of the file and `feature` made `incoming` of it,
    /// and merging `feature` stopped on the conflict, which is open in a tab.
    fn conflicted(current: Option<&str>) -> (TempDir, Workbench) {
        let (tmp, mut workbench) = merged(current);
        workbench.handle_key(press(keys::OPEN_DIFF));
        paint(&mut workbench, WIDTH, HEIGHT);
        (tmp, workbench)
    }

    /// [`conflicted`] with the conflict selected rather than open.
    fn merged(current: Option<&str>) -> (TempDir, Workbench) {
        merged_in(&[FILE], current)
    }

    /// [`merged`] with each of `files` conflicted the same way.
    fn merged_in(files: &[&str], current: Option<&str>) -> (TempDir, Workbench) {
        let tmp = TempDir::new().expect("a temporary directory");
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", MAIN]);
        commit(dir, files, Some(BASE));
        git(dir, &["checkout", "-q", "-b", FEATURE]);
        commit(dir, files, Some(INCOMING));
        git(dir, &["checkout", "-q", MAIN]);
        commit(dir, files, current);
        assert!(
            !run(dir, &["merge", "-q", FEATURE]).status.success(),
            "{DID_NOT_CONFLICT}"
        );
        let mut workbench = Workbench::new(WorkbenchStyles::default());
        workbench.open(dir);
        workbench.handle_leader(press(keys::VIEW_SOURCE_CONTROL));
        workbench.scm.select(Section::Unstaged, Some(0));
        paint(&mut workbench, WIDTH, HEIGHT);
        (tmp, workbench)
    }

    fn caret_conflict(workbench: &Workbench) -> Option<usize> {
        let tab = workbench.editor.active()?;
        tab.conflict_at(tab.buffer.cursor().line)
    }

    fn still_conflicted(dir: &Path) -> bool {
        let repo = Repo::discover(dir).expect("a repository");
        Engine::current()
            .conflict_sides(
                &Checked::worktree(&repo).expect("a worktree"),
                FILE,
                &|| false,
            )
            .expect("the index")
            .is_some()
    }

    fn on_disk(dir: &Path) -> Option<String> {
        fs::read_to_string(dir.join(FILE)).ok()
    }

    fn flash(workbench: &Workbench) -> &str {
        workbench.flash.as_deref().unwrap_or_default()
    }

    fn unresolved(workbench: &Workbench) -> Option<usize> {
        workbench
            .editor
            .active()
            .and_then(Tab::resolver)
            .map(|resolver| resolver.unresolved())
    }

    #[test]
    fn a_conflicted_change_opens_on_its_first_conflict() {
        let (_tmp, workbench) = conflicted(Some(CURRENT));

        let tab = workbench.editor.active().expect(NOT_MERGE_TAB);
        assert!(
            tab.resolver().is_some_and(|resolver| resolver.is_text()),
            "{NOT_MERGE_TAB}"
        );
        assert_eq!(caret_conflict(&workbench), Some(0), "{NOT_MERGE_TAB}");
    }

    #[test_case(keys::ACCEPT_CURRENT, KEPT_CURRENT ; "accept current")]
    #[test_case(keys::ACCEPT_INCOMING, KEPT_INCOMING ; "accept incoming")]
    #[test_case(keys::ACCEPT_BOTH, KEPT_BOTH ; "accept both")]
    fn an_accept_key_in_every_conflict_resolves_the_file(accept: keys::Bind, expected: &str) {
        let (tmp, mut workbench) = conflicted(Some(CURRENT));

        for bind in [accept, keys::NEXT_CONFLICT, accept, keys::MARK_RESOLVED] {
            workbench.handle_key(press(bind));
        }

        assert_eq!(
            on_disk(tmp.path()).as_deref(),
            Some(expected),
            "{NOT_RESOLVED}"
        );
        assert!(!still_conflicted(tmp.path()), "{NOT_RESOLVED}");
        assert_eq!(
            git(tmp.path(), &["status", "--porcelain"]),
            STAGED_EDIT,
            "{NOT_RESOLVED}"
        );
        assert!(
            workbench.editor.active().and_then(Tab::resolver).is_none(),
            "{NOT_RESOLVED}"
        );
    }

    #[test_case(keys::NEXT_CONFLICT ; "next")]
    #[test_case(keys::PREVIOUS_CONFLICT ; "previous")]
    fn stepping_visits_each_conflict_and_wraps(step: keys::Bind) {
        let (_tmp, mut workbench) = conflicted(Some(CURRENT));
        let mut visited = Vec::new();

        for _ in 0..2 {
            workbench.handle_key(press(step));
            visited.push(caret_conflict(&workbench));
        }

        assert_eq!(visited, vec![Some(1), Some(0)], "{WRONG_STEP}");
    }

    #[test]
    fn a_conflict_left_open_keeps_the_file_conflicted() {
        let (tmp, mut workbench) = conflicted(Some(CURRENT));
        let marked = on_disk(tmp.path());

        for bind in [
            keys::ACCEPT_CURRENT,
            keys::ACCEPT_CURRENT,
            keys::NEXT_CONFLICT,
            keys::ACCEPT_INCOMING,
            keys::MARK_RESOLVED,
        ] {
            workbench.handle_key(press(bind));
        }

        assert!(flash(&workbench).contains(UNRESOLVED), "{NO_FLASH}");
        assert_eq!(on_disk(tmp.path()), marked, "{RESOLVED_EARLY}");
        assert!(still_conflicted(tmp.path()), "{RESOLVED_EARLY}");
    }

    #[test]
    fn an_accept_outside_a_conflict_says_where_to_go() {
        let (_tmp, mut workbench) = conflicted(Some(CURRENT));
        workbench.handle_key(press(keys::TEXT_START));

        workbench.handle_key(press(keys::ACCEPT_CURRENT));

        assert!(
            flash(&workbench).starts_with(OUTSIDE_CONFLICT),
            "{NO_FLASH}"
        );
        assert_eq!(unresolved(&workbench), Some(2), "{NO_FLASH}");
    }

    #[test]
    fn a_conflict_that_moved_is_read_again() {
        let (tmp, mut workbench) = conflicted(Some(CURRENT));
        for bind in [
            keys::ACCEPT_CURRENT,
            keys::NEXT_CONFLICT,
            keys::ACCEPT_CURRENT,
        ] {
            workbench.handle_key(press(bind));
        }
        fs::write(tmp.path().join(FILE), EDITED).expect("an edit");

        workbench.handle_key(press(keys::MARK_RESOLVED));

        assert_eq!(flash(&workbench), STALE_RELOADED, "{NOT_RELOADED}");
        assert_eq!(
            on_disk(tmp.path()).as_deref(),
            Some(EDITED),
            "{NOT_RELOADED}"
        );
        assert!(still_conflicted(tmp.path()), "{NOT_RELOADED}");
        assert_eq!(unresolved(&workbench), Some(2), "{NOT_RELOADED}");
    }

    #[test]
    fn a_conflict_opens_once_its_read_lands() {
        let (_tmp, mut workbench) = merged(Some(CURRENT));
        *workbench.scm.reads_mut() = ScmReads::manual();

        workbench.handle_key(press(keys::OPEN_DIFF));
        assert_eq!(unresolved(&workbench), None, "{OPENED_EARLY}");
        assert!(workbench.is_reading_git(), "{OPENED_EARLY}");
        workbench.scm.reads_mut().finish_next();
        assert!(workbench.tick().0);

        assert_eq!(unresolved(&workbench), Some(2), "{NOT_MERGE_TAB}");
        assert_eq!(caret_conflict(&workbench), Some(0), "{NOT_MERGE_TAB}");
    }

    #[test]
    fn a_conflict_settled_before_its_read_lands_opens_as_a_diff() {
        let (tmp, mut workbench) = merged(Some(CURRENT));
        *workbench.scm.reads_mut() = ScmReads::manual();
        workbench.handle_key(press(keys::OPEN_DIFF));
        git(tmp.path(), &["add", FILE]);

        workbench.scm.reads_mut().finish_next();
        workbench.tick();
        assert!(workbench.is_reading_git(), "{NOT_DIFF}");
        workbench.scm.reads_mut().finish_next();
        workbench.tick();

        let tab = workbench.editor.active().expect(NOT_DIFF);
        assert!(tab.diff_rows().is_some(), "{NOT_DIFF}");
        assert!(tab.resolver().is_none(), "{NOT_DIFF}");
    }

    #[test]
    fn a_conflict_landing_after_another_change_was_opened_opens_nothing() {
        let (tmp, mut workbench) = merged(Some(CURRENT));
        fs::write(tmp.path().join(LATER), EDITED).expect("a later change");
        workbench.handle_key(press(keys::REFRESH));
        *workbench.scm.reads_mut() = ScmReads::manual();
        workbench.handle_key(press(keys::OPEN_DIFF));
        workbench.focus = Focus::Sidebar;
        workbench.scm.select(Section::Unstaged, Some(1));
        assert_eq!(
            workbench
                .scm
                .selected_change()
                .map(|change| change.relative.as_str()),
            Some(LATER),
            "{OPENED_STALE}"
        );
        workbench.handle_key(press(keys::OPEN_DIFF));

        workbench.scm.reads_mut().finish_next();
        workbench.scm.reads_mut().finish_next();
        workbench.tick();

        assert_eq!(workbench.editor.tabs().len(), 1, "{OPENED_STALE}");
        let tab = workbench.editor.active().expect(OPENED_STALE);
        assert!(tab.resolver().is_none(), "{OPENED_STALE}");
        assert!(tab.diff_rows().is_some(), "{OPENED_STALE}");
    }

    #[test]
    fn a_diff_landing_after_a_conflict_was_opened_opens_nothing() {
        let (tmp, mut workbench) = merged(Some(CURRENT));
        fs::write(tmp.path().join(LATER), EDITED).expect("a later change");
        workbench.handle_key(press(keys::REFRESH));
        *workbench.scm.reads_mut() = ScmReads::manual();
        workbench.scm.select(Section::Unstaged, Some(1));
        workbench.handle_key(press(keys::OPEN_DIFF));
        workbench.focus = Focus::Sidebar;
        workbench.scm.select(Section::Unstaged, Some(0));
        workbench.handle_key(press(keys::OPEN_DIFF));

        workbench.scm.reads_mut().finish_next();
        workbench.scm.reads_mut().finish_next();
        workbench.tick();

        assert_eq!(workbench.editor.tabs().len(), 1, "{OPENED_STALE}");
        assert_eq!(unresolved(&workbench), Some(2), "{OPENED_STALE}");
    }

    #[test]
    fn a_conflict_asked_before_the_workbench_closed_owes_nothing() {
        let (_tmp, mut workbench) = merged(Some(CURRENT));
        *workbench.scm.reads_mut() = ScmReads::manual();
        workbench.handle_key(press(keys::OPEN_DIFF));

        workbench.close();

        assert!(!workbench.is_reading_git(), "{CLOSED_READ_OWED}");
    }

    #[test]
    fn a_conflict_settled_elsewhere_closes_its_tab_once_read_again() {
        let (tmp, mut workbench) = conflicted(Some(CURRENT));
        *workbench.scm.reads_mut() = ScmReads::manual();
        workbench.handle_key(press(keys::ACCEPT_CURRENT));
        workbench.handle_key(press(keys::NEXT_CONFLICT));
        workbench.handle_key(press(keys::ACCEPT_CURRENT));
        git(tmp.path(), &["add", FILE]);

        workbench.handle_key(press(keys::MARK_RESOLVED));
        workbench.scm.reads_mut().finish_next();
        assert_eq!(
            workbench.tick().1.as_deref(),
            Some(STALE_RELOADED),
            "{NOT_RELOADED}"
        );
        assert!(workbench.editor.active().is_some(), "{REREAD_EARLY}");
        workbench.scm.reads_mut().finish_next();
        workbench.tick();

        assert!(workbench.editor.active().is_none(), "{NOT_CLOSED}");
    }

    #[test]
    fn a_conflict_read_again_lands_in_no_other_merge_tab() {
        let (tmp, mut workbench) = merged_in(&[FILE, OTHER], Some(CURRENT));
        workbench.handle_key(press(keys::OPEN_DIFF));
        workbench.focus = Focus::Sidebar;
        workbench.scm.select(Section::Unstaged, Some(1));
        workbench.handle_key(press(keys::OPEN_DIFF));
        workbench.handle_key(press(keys::ACCEPT_CURRENT));
        workbench.editor.select(0);
        *workbench.scm.reads_mut() = ScmReads::manual();
        fs::write(tmp.path().join(FILE), EDITED).expect("an edit");

        workbench.handle_key(press(keys::ACCEPT_CURRENT));
        workbench.handle_key(press(keys::NEXT_CONFLICT));
        workbench.handle_key(press(keys::ACCEPT_CURRENT));
        workbench.handle_key(press(keys::MARK_RESOLVED));
        workbench.scm.reads_mut().finish_next();
        assert_eq!(
            workbench.tick().1.as_deref(),
            Some(STALE_RELOADED),
            "{NOT_RELOADED}"
        );
        workbench.editor.close_active();
        workbench.scm.reads_mut().finish_next();
        workbench.tick();

        assert_eq!(workbench.editor.tabs().len(), 1, "{REREAD_ELSEWHERE}");
        assert_eq!(unresolved(&workbench), Some(1), "{REREAD_ELSEWHERE}");
    }

    #[test_case(false ; "into its tab")]
    #[test_case(true ; "not into the file opened where its tab was")]
    fn a_conflict_read_again_lands(replaced: bool) {
        let (tmp, mut workbench) = conflicted(Some(CURRENT));
        *workbench.scm.reads_mut() = ScmReads::manual();
        for bind in [
            keys::ACCEPT_CURRENT,
            keys::NEXT_CONFLICT,
            keys::ACCEPT_CURRENT,
        ] {
            workbench.handle_key(press(bind));
        }
        fs::write(tmp.path().join(FILE), EDITED).expect("an edit");

        workbench.handle_key(press(keys::MARK_RESOLVED));
        workbench.scm.reads_mut().finish_next();
        workbench.tick();
        assert_eq!(unresolved(&workbench), Some(0), "{REREAD_EARLY}");
        if replaced {
            workbench.editor.close_active();
            workbench.open_file(&tmp.path().join(FILE).into(), None);
        }
        workbench.scm.reads_mut().finish_next();
        workbench.tick();

        let expected = match replaced {
            true => None,
            false => Some(2),
        };
        assert_eq!(unresolved(&workbench), expected, "{NOT_RELOADED}");
    }

    #[test_case(MenuAction::KeepCurrent, None, AS_HEAD ; "keep the deletion")]
    #[test_case(MenuAction::KeepIncoming, Some(INCOMING), STAGED_ADDITION ; "keep the edit")]
    #[test_case(MenuAction::DeleteFile, None, AS_HEAD ; "delete the file")]
    fn a_deleted_side_is_settled_from_the_chooser(
        action: MenuAction,
        expected: Option<&str>,
        status: &str,
    ) {
        let (tmp, mut workbench) = conflicted(None);
        workbench.handle_key(press(keys::ACCEPT_INCOMING));
        assert_eq!(flash(&workbench), SETTLED_WHOLE, "{WRONG_CHOOSER}");

        workbench.handle_key(press(keys::MARK_RESOLVED));
        let menu = workbench.menu.take().expect(WRONG_CHOOSER);
        assert!(
            menu.items().contains(&Item::Action(action)),
            "{WRONG_CHOOSER}"
        );
        assert!(
            matches!(menu.target(), Target::Conflict(_)),
            "{WRONG_CHOOSER}"
        );
        workbench.run_menu(action, menu.target());

        assert_eq!(on_disk(tmp.path()).as_deref(), expected, "{WRONG_CHOOSER}");
        assert!(!still_conflicted(tmp.path()), "{WRONG_CHOOSER}");
        assert_eq!(
            git(tmp.path(), &["status", "--porcelain"]),
            status,
            "{WRONG_CHOOSER}"
        );
    }

    #[test]
    fn a_click_on_an_accept_hint_accepts() {
        let (_tmp, mut workbench) = conflicted(Some(CURRENT));
        let hint = workbench
            .hint_hits
            .iter()
            .find(|(_, bind)| *bind == keys::ACCEPT_INCOMING)
            .map(|(rect, _)| *rect)
            .expect(NOT_CLICKABLE);

        assert_eq!(
            workbench.pointer_shape(Position::new(hint.x, hint.y)),
            PointerShape::Pointer,
            "{NOT_CLICKABLE}"
        );
        workbench.handle_mouse(click(hint.x, hint.y));

        assert_eq!(unresolved(&workbench), Some(1), "{NOT_CLICKABLE}");
    }
}
