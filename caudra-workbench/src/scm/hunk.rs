//! What a diff tab over a change needs to move one of its hunks: which side of
//! the change it shows, and the sides it was read from, by their hashes, so a
//! hunk read from an older diff is refused rather than spliced into new text.

use std::ops::Range;

use caudra_diff::wire::content_hash;

use super::diff::{DiffSides, HunkSpan};
use super::repo::{Change, HunkAction, HunkEdit, LineRange};

#[derive(Clone)]
pub struct ChangeDiff {
    relative: String,
    from: Option<String>,
    staged: bool,
    /// The tab's title before a badge, which a reread diff is titled from.
    title: String,
    old_hash: String,
    new_hash: String,
}

impl ChangeDiff {
    pub fn new(change: &Change, title: String, sides: &DiffSides) -> Self {
        Self {
            relative: change.relative.clone(),
            from: change.from.clone(),
            staged: change.staged,
            title,
            old_hash: content_hash(sides.old.as_bytes()),
            new_hash: content_hash(sides.new.as_bytes()),
        }
    }

    /// The same change read again from `sides`.
    pub fn reread(&self, sides: &DiffSides) -> Self {
        Self {
            old_hash: content_hash(sides.old.as_bytes()),
            new_hash: content_hash(sides.new.as_bytes()),
            ..self.clone()
        }
    }

    pub fn relative(&self) -> &str {
        &self.relative
    }

    pub fn from(&self) -> Option<&str> {
        self.from.as_deref()
    }

    /// Whether the diff compares the index with `HEAD`, rather than the
    /// working tree with the index.
    pub fn staged(&self) -> bool {
        self.staged
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// Whether `action` applies to this side of the change: the working tree's
    /// hunks are staged or reverted, and the index's are unstaged.
    pub fn allows(&self, action: HunkAction) -> bool {
        match action {
            HunkAction::Stage | HunkAction::Revert => !self.staged,
            HunkAction::Unstage => self.staged,
        }
    }

    /// The edit that does `action` to the hunk `span` covers.
    pub fn edit(&self, span: &HunkSpan, action: HunkAction) -> HunkEdit {
        let range = |lines: &Range<usize>| LineRange {
            start: lines.start,
            len: lines.len(),
        };
        HunkEdit {
            path: self.relative.clone(),
            from: self.from.clone(),
            action,
            before: range(&span.before),
            after: range(&span.after),
            old_hash: self.old_hash.clone(),
            new_hash: self.new_hash.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use test_case::test_case;

    use super::ChangeDiff;
    use crate::fs::tree::GitMark;
    use crate::scm::diff::{DiffSides, line_unified};
    use crate::scm::repo::{Change, HunkAction};

    const PATH: &str = "x.txt";
    const OLD: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
    const NEW: &str = "a\nB\nc\nd\ne\nf\ng\nh\ni\nj\nK\nl\nm\n";
    const WRONG_RANGES: &str = "a hunk's edit names the lines its rows cover on each side";
    const WRONG_SIDE: &str = "the working tree stages or reverts, and the index unstages";

    fn change(staged: bool) -> Change {
        Change {
            relative: PATH.to_owned(),
            from: None,
            path: PathBuf::from(PATH),
            staged,
            mark: GitMark::Modified,
            repository: false,
        }
    }

    #[test_case(0, (1, 5), (1, 5) ; "first hunk")]
    #[test_case(1, (8, 5), (8, 6) ; "second hunk")]
    fn an_edit_covers_its_hunk(index: usize, before: (usize, usize), after: (usize, usize)) {
        let sides = DiffSides {
            old: OLD.to_owned(),
            new: NEW.to_owned(),
        };
        let diff = line_unified(PATH, OLD, NEW);
        let span = diff
            .rows
            .iter()
            .filter_map(|row| row.hunk.as_ref())
            .find(|span| span.index == index)
            .expect(WRONG_RANGES);
        let edit =
            ChangeDiff::new(&change(false), String::new(), &sides).edit(span, HunkAction::Stage);

        assert_eq!(
            (
                (edit.before.start, edit.before.len),
                (edit.after.start, edit.after.len)
            ),
            (before, after),
            "{WRONG_RANGES}"
        );
    }

    #[test_case(false, HunkAction::Stage, true ; "working stages")]
    #[test_case(false, HunkAction::Revert, true ; "working reverts")]
    #[test_case(false, HunkAction::Unstage, false ; "working cannot unstage")]
    #[test_case(true, HunkAction::Unstage, true ; "staged unstages")]
    #[test_case(true, HunkAction::Stage, false ; "staged cannot stage")]
    #[test_case(true, HunkAction::Revert, false ; "staged cannot revert")]
    fn each_side_allows_its_own_actions(staged: bool, action: HunkAction, allowed: bool) {
        let sides = DiffSides {
            old: String::new(),
            new: String::new(),
        };
        let diff = ChangeDiff::new(&change(staged), String::new(), &sides);

        assert_eq!(diff.allows(action), allowed, "{WRONG_SIDE}");
    }
}
