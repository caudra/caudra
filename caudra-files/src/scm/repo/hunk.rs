//! Staging, unstaging and reverting one hunk of a diff. The lines a hunk
//! covers on one side replace the lines it covers on the other, byte for byte,
//! so line endings and a missing final newline survive the move.

use std::fs;
use std::io::ErrorKind;
use std::ops::Range;

use caudra_diff::wire::content_hash;
use caudra_diff::{DiffHunk, DiffLine};
use gix::Repository;
use gix::index::entry::{Mode, Stat};
use serde::Deserialize;

use super::{Basis, Repo, ScmError, file_mode, set_entry};
use crate::fs::confined::{self, MAX_FILE_BYTES, Root};
use crate::fs::read::SaveError;
use crate::fs::swap::{Replacement, Swap};
use crate::scm::engine::EntryAt;

const NEWLINE: char = '\n';
const CARRIAGE_RETURN: char = '\r';
const LF: &str = "\n";
const CRLF: &str = "\r\n";
pub const STALE_HUNK: &str =
    "The file changed after its diff was read. Reload the diff and try again";
const HUNK_CONFLICTED: &str = "Resolve this file's merge conflict before changing it hunk by hunk";
pub const HUNK_OUTSIDE: &str = "The hunk's line ranges fall outside the file";
pub const NO_HUNK_SIDE: &str = "Neither side of this diff has the file";
const NOT_TEXT: &str = "Only a text file can be changed hunk by hunk";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HunkAction {
    /// Copies a hunk of the working tree's changes into the index.
    Stage,
    /// Puts `HEAD`'s lines back over a hunk of the staged changes.
    Unstage,
    /// Puts the index's lines back over a hunk of the working tree's changes,
    /// on disk.
    Revert,
}

/// The lines `start..start + len`, 1-based, sent as `[start, len]`. An empty
/// range sits just before line `start`, which is one past the last line at
/// the end of the text.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "[usize; 2]")]
pub struct LineRange {
    pub start: usize,
    pub len: usize,
}

/// One hunk to move, and the diff it was read from.
///
/// [`HunkAction::Stage`] and [`HunkAction::Revert`] take a hunk of the working
/// tree's diff, whose old side is the index entry at `from` (else `path`) and
/// whose new side is the file on disk at `path`. [`HunkAction::Unstage`] takes
/// a hunk of the staged diff, whose old side is `HEAD`'s file at `from` (else
/// `path`) and whose new side is the index entry at `path`. A side with no
/// file reads as empty. These are the sides `git/diff` returns for its
/// `working` and `staged` targets. Lines are what [`str::lines`] yields.
///
/// `before` and `after` come from one hunk of the diff's structure:
/// `before = [before_start, n]` where `n` counts its rows with an old line
/// (`=`, `~` and `-`), and `after = [after_start, m]` where `m` counts its rows
/// with a new line (`=`, `~` and `+`). [`HunkEdit::of`] does this for a
/// [`DiffHunk`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HunkEdit {
    pub path: String,
    /// Where a rename moved the file from, where the old side is read.
    pub from: Option<String>,
    pub action: HunkAction,
    pub before: LineRange,
    pub after: LineRange,
    /// [`content_hash`] of the old side the hunk was read from.
    pub old_hash: String,
    /// [`content_hash`] of the new side the hunk was read from.
    pub new_hash: String,
}

#[derive(Debug, thiserror::Error)]
pub enum HunkError {
    #[error("{STALE_HUNK}")]
    Stale,
    #[error("{HUNK_CONFLICTED}")]
    Conflicted,
    #[error("{HUNK_OUTSIDE}")]
    OutOfRange,
    #[error("{NO_HUNK_SIDE}")]
    Missing,
    #[error("{NOT_TEXT}")]
    NotText,
    #[error(transparent)]
    Scm(#[from] ScmError),
    #[error(transparent)]
    File(confined::Error),
}

impl From<confined::Error> for HunkError {
    fn from(error: confined::Error) -> Self {
        match error {
            confined::Error::Save(SaveError::Stale(_)) => Self::Stale,
            error => Self::File(error),
        }
    }
}

/// [`HunkError::Stale`] for a write refused because what it was prepared from changed.
fn stale_when_changed(error: ScmError) -> HunkError {
    match error {
        ScmError::Changed(_) => HunkError::Stale,
        error => error.into(),
    }
}

/// One side of a diff: its bytes, empty where it has no file, and the mode of
/// the file where it has one.
#[derive(Default)]
struct Side {
    bytes: Vec<u8>,
    mode: Option<Mode>,
}

impl From<[usize; 2]> for LineRange {
    fn from([start, len]: [usize; 2]) -> Self {
        Self { start, len }
    }
}

impl LineRange {
    /// The 0-based indices of these lines among `count` lines.
    fn within(&self, count: usize) -> Result<Range<usize>, HunkError> {
        let start = self.start.checked_sub(1).ok_or(HunkError::OutOfRange)?;
        let end = start
            .checked_add(self.len)
            .filter(|end| *end <= count)
            .ok_or(HunkError::OutOfRange)?;
        Ok(start..end)
    }
}

impl HunkEdit {
    /// The edit that moves `hunk` of the diff from `old` to `new`.
    pub fn of(
        path: String,
        from: Option<String>,
        action: HunkAction,
        hunk: &DiffHunk,
        old: &[u8],
        new: &[u8],
    ) -> Self {
        let (before, after) = hunk
            .lines
            .iter()
            .map(DiffLine::sides)
            .fold((0, 0), |(before, after), (old, new)| {
                (before + usize::from(old), after + usize::from(new))
            });
        Self {
            path,
            from,
            action,
            before: LineRange {
                start: hunk.before_start,
                len: before,
            },
            after: LineRange {
                start: hunk.after_start,
                len: after,
            },
            old_hash: content_hash(old),
            new_hash: content_hash(new),
        }
    }
}

impl Side {
    fn text(&self) -> Result<&str, HunkError> {
        let text = str::from_utf8(&self.bytes).map_err(|_| HunkError::NotText)?;
        match self.mode {
            Some(Mode::SYMLINK) => Err(HunkError::NotText),
            _ if text.contains('\0') => Err(HunkError::NotText),
            _ => Ok(text),
        }
    }
}

impl Repo {
    /// Moves one hunk: [`HunkAction::Stage`] puts its new lines over its old
    /// ones in the index, [`HunkAction::Unstage`] its old lines over its new
    /// ones in the index, and [`HunkAction::Revert`] its old lines over its
    /// new ones on disk. Where that leaves a side empty whose counterpart has
    /// no file, the file goes too: unstaging the only hunk of an added file
    /// drops its entry. Refuses with [`HunkError::Stale`] unless both sides
    /// still hash to what `edit` names.
    pub fn apply_hunk(&self, root: &Root, edit: &HunkEdit) -> Result<(), HunkError> {
        let repo = self.open()?;
        let before = edit.from.as_deref().unwrap_or(&edit.path);
        let basis = self.basis(&repo, &[&edit.path, before])?;
        if basis.conflicted(&edit.path) {
            return Err(HunkError::Conflicted);
        }
        let (old, new, present) = match edit.action {
            HunkAction::Stage | HunkAction::Revert => {
                let [old] = self.hunk_sides(&basis, [(EntryAt::Index, before)])?;
                let present = root.present(&edit.path)?;
                (old, working_side(root, &edit.path)?, Some(present))
            }
            HunkAction::Unstage => {
                let [old, new] = self.hunk_sides(
                    &basis,
                    [(EntryAt::Head, before), (EntryAt::Index, &edit.path)],
                )?;
                (old, new, None)
            }
        };
        if content_hash(&old.bytes) != edit.old_hash || content_hash(&new.bytes) != edit.new_hash {
            return Err(HunkError::Stale);
        }
        if old.mode.is_none() && new.mode.is_none() {
            return Err(HunkError::Missing);
        }
        let (old_text, new_text) = (old.text()?, new.text()?);
        match edit.action {
            HunkAction::Stage => {
                let staged = splice(old_text, &edit.before, new_text, &edit.after)?;
                self.stage_spliced(&repo, &basis, &edit.path, staged, &old, &new)
            }
            HunkAction::Unstage => {
                let unstaged = splice(new_text, &edit.after, old_text, &edit.before)?;
                self.stage_spliced(&repo, &basis, &edit.path, unstaged, &new, &old)
            }
            HunkAction::Revert => {
                let reverted = splice(new_text, &edit.after, old_text, &edit.before)?;
                let _locked = self
                    .lock_index(&repo, Some(&basis))
                    .map_err(stale_when_changed)?;
                root.swap(vec![Swap {
                    relative: edit.path.clone(),
                    expected: present.ok_or(HunkError::Missing)?,
                    replacement: reverted_file(&reverted, &old, &new),
                }])?
                .keep();
                Ok(())
            }
        }
    }

    /// Points the index entry at `relative` at `spliced`, keeping the mode of
    /// the `index` side it replaces, or drops it when `spliced` is empty and
    /// the `source` it was taken from has no file. Written only while `basis`
    /// still stands.
    fn stage_spliced(
        &self,
        repo: &Repository,
        basis: &Basis,
        relative: &str,
        spliced: String,
        index: &Side,
        source: &Side,
    ) -> Result<(), HunkError> {
        let emptied = spliced.is_empty() && source.mode.is_none();
        let entry = match index.mode.or(source.mode) {
            Some(mode) if !emptied => {
                let id = repo
                    .write_blob(spliced)
                    .map_err(|error| ScmError::Write(error.to_string()))?
                    .detach();
                Some((id, mode, Stat::default()))
            }
            _ => None,
        };
        let mut locked = self
            .lock_index(repo, Some(basis))
            .map_err(stale_when_changed)?;
        set_entry(&mut locked.index, relative, entry);
        Ok(locked.write()?)
    }

    /// The sides `asks` names, read in the git engine.
    fn hunk_sides<const N: usize>(
        &self,
        basis: &Basis,
        asks: [(EntryAt, &str); N],
    ) -> Result<[Side; N], ScmError> {
        let mut entries = self
            .entries(basis, &asks, Some(MAX_FILE_BYTES))?
            .into_iter();
        Ok(asks.map(|_| {
            entries
                .next()
                .flatten()
                .map_or_else(Side::default, |entry| Side {
                    bytes: entry.bytes.unwrap_or_default(),
                    mode: Some(entry.mode),
                })
        }))
    }
}

fn working_side(root: &Root, relative: &str) -> Result<Side, HunkError> {
    let metadata = match fs::symlink_metadata(root.entry_path(relative)?) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Side::default()),
        Err(error) => return Err(confined::Error::Io(error).into()),
        Ok(metadata) => metadata,
    };
    let bytes = match metadata.file_type().is_symlink() {
        true => root.read_link(relative)?,
        false => root.read(relative)?,
    };
    Ok(Side {
        bytes,
        mode: Some(file_mode(&metadata)),
    })
}

/// What takes the place of the `working` file once a hunk is reverted: `reverted`, executable
/// as the file there is or else as `index` is, or no file when `reverted` is empty and `index`
/// has no file.
fn reverted_file<'a>(reverted: &'a str, index: &Side, working: &Side) -> Replacement<'a> {
    if reverted.is_empty() && index.mode.is_none() {
        return Replacement::Missing;
    }
    Replacement::File {
        contents: Box::new(reverted.as_bytes()),
        executable: working.mode.or(index.mode) == Some(Mode::FILE_EXECUTABLE),
    }
}

/// `target` with its lines in `replaced` swapped for `source`'s lines in
/// `taken`, each line keeping its own ending. A last line without a newline
/// that no longer ends the text gets `target`'s line ending.
fn splice(
    target: &str,
    replaced: &LineRange,
    source: &str,
    taken: &LineRange,
) -> Result<String, HunkError> {
    let target_lines: Vec<&str> = target.split_inclusive(NEWLINE).collect();
    let source_lines: Vec<&str> = source.split_inclusive(NEWLINE).collect();
    let replaced = replaced.within(target_lines.len())?;
    let taken = taken.within(source_lines.len())?;
    let ending = line_ending(target)
        .or_else(|| line_ending(source))
        .unwrap_or(LF);
    let lines = target_lines[..replaced.start]
        .iter()
        .chain(&source_lines[taken])
        .chain(&target_lines[replaced.end..]);
    let mut spliced = String::with_capacity(target.len() + source.len());
    for line in lines {
        if !spliced.is_empty() && !spliced.ends_with(NEWLINE) {
            spliced.push_str(ending);
        }
        spliced.push_str(line);
    }
    Ok(spliced)
}

/// The ending of `text`'s first line, `None` when it has no newline.
fn line_ending(text: &str) -> Option<&'static str> {
    let end = text.find(NEWLINE)?;
    Some(match text[..end].ends_with(CARRIAGE_RETURN) {
        true => CRLF,
        false => LF,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

    use caudra_diff::{DiffHunk, diff_untimed};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{HunkAction, HunkEdit, HunkError, LineRange, splice};
    #[cfg(unix)]
    use crate::fs::confined::Error;
    use crate::fs::confined::Root;
    #[cfg(unix)]
    use crate::fs::read::SaveError;
    use crate::scm::repo::{MEANWHILE, Repo};

    const FILE: &str = "file.txt";
    const MOVED: &str = "moved.txt";
    const TWELVE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
    const TWO_CHANGES: &str = "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n10\neleven\n12\n";
    const FIRST_CHANGE: &str = "1\ntwo\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n";
    const LAST_CHANGE: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\neleven\n12\n";
    const ADDED_LINE: &str = "1\n2\n3\n4\n5\n6\nsix and a half\n7\n8\n9\n10\n11\n12\n";
    const DELETED_LINE: &str = "1\n2\n3\n4\n5\n7\n8\n9\n10\n11\n12\n";
    const LAST_UNTERMINATED: &str = "a\nb";
    const LAST_CHANGED_UNTERMINATED: &str = "a\nB";
    const LINE_ADDED_UNTERMINATED: &str = "a\nb\nc";
    const LAST_CHANGED_TERMINATED: &str = "a\nB\n";
    const TERMINATED: &str = "a\nb\n";
    const TEST_AUTHOR: &str = "Workbench Test";
    const TEST_EMAIL: &str = "test@example.invalid";
    const NO_GLOBAL_CONFIG: &str = "no-global-gitconfig";
    const MOVED_WRONG: &str = "the hunk did not land byte for byte";
    const NOT_ROUND_TRIP: &str = "moving every hunk must equal moving the whole file";
    const NOT_STALE: &str = "a hunk of a diff that changed must be refused as stale";
    const OVERWRITTEN: &str = "a refused hunk must leave the index as the other write left it";
    const FILE_OVERWRITTEN: &str = "a refused hunk must leave the file as the other write left it";
    #[cfg(unix)]
    const NOT_EXECUTABLE: &str = "a reverted hunk must keep the file executable";
    #[cfg(unix)]
    const EXECUTABLE_MODE: u32 = 0o755;
    const CONFLICT_STAGES: [Option<&str>; 3] =
        [Some(TWELVE), Some(FIRST_CHANGE), Some(LAST_CHANGE)];
    const NOT_REFUSED: &str = "a hunk outside its file must be refused";
    const HUNKS_LEFT: &str = "the diff kept producing hunks";
    const MAX_HUNKS: usize = 100;

    fn crlf(text: &str) -> String {
        text.replace('\n', "\r\n")
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", dir.join(NO_GLOBAL_CONFIG))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", TEST_AUTHOR)
            .env("GIT_AUTHOR_EMAIL", TEST_EMAIL)
            .env("GIT_COMMITTER_NAME", TEST_AUTHOR)
            .env("GIT_COMMITTER_EMAIL", TEST_EMAIL)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    struct Fixture {
        tmp: TempDir,
        repo: Repo,
        root: Root,
    }

    impl Fixture {
        /// `HEAD` holds `head` at `path`, and so does the index.
        fn committed(path: &str, head: &str) -> Self {
            let tmp = TempDir::new().unwrap();
            let dir = tmp.path();
            git(dir, &["init", "-q"]);
            fs::write(dir.join(path), head).unwrap();
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-q", "-m", "head"]);
            Self {
                repo: Repo::discover(dir).unwrap(),
                root: Root::new(dir).unwrap(),
                tmp,
            }
        }

        /// `HEAD` holds `head`, the index `staged`, the disk `working`.
        fn new(head: &str, staged: &str, working: &str) -> Self {
            let fixture = Self::committed(FILE, head);
            fixture.write(FILE, staged);
            git(fixture.tmp.path(), &["add", FILE]);
            fixture.write(FILE, working);
            fixture
        }

        fn write(&self, path: &str, text: &str) {
            fs::write(self.tmp.path().join(path), text).unwrap();
        }

        fn head(&self, path: &str) -> Vec<u8> {
            self.repo.head_bytes(path).unwrap().unwrap_or_default()
        }

        fn index(&self, path: &str) -> Vec<u8> {
            self.repo
                .indexed_file(path)
                .unwrap()
                .map(|file| file.bytes)
                .unwrap_or_default()
        }

        fn working(&self, path: &str) -> Vec<u8> {
            fs::read(self.tmp.path().join(path)).unwrap_or_default()
        }

        /// The old and new side of the diff `action` takes its hunk from.
        fn sides(&self, action: HunkAction, path: &str, from: Option<&str>) -> [Vec<u8>; 2] {
            let before = from.unwrap_or(path);
            match action {
                HunkAction::Stage | HunkAction::Revert => [self.index(before), self.working(path)],
                HunkAction::Unstage => [self.head(before), self.index(path)],
            }
        }

        /// Hunk `nth` of the diff `action` takes its hunk from, as a client
        /// reads it, or `None` when the diff has fewer hunks.
        fn edit(
            &self,
            action: HunkAction,
            path: &str,
            from: Option<&str>,
            nth: usize,
        ) -> Option<HunkEdit> {
            let [old, new] = self.sides(action, path, from);
            let hunks: Vec<DiffHunk> = diff_untimed(
                Some(Path::new(path)),
                str::from_utf8(&old).unwrap(),
                str::from_utf8(&new).unwrap(),
            )
            .hunks;
            Some(HunkEdit::of(
                path.to_owned(),
                from.map(str::to_owned),
                action,
                hunks.get(nth)?,
                &old,
                &new,
            ))
        }

        fn apply(&self, action: HunkAction, path: &str, from: Option<&str>, nth: usize) {
            let edit = self.edit(action, path, from, nth).unwrap();
            self.repo.apply_hunk(&self.root, &edit).unwrap();
        }

        /// Moves the diff's first hunk until it has none left.
        fn apply_all(&self, action: HunkAction) {
            for _ in 0..MAX_HUNKS {
                match self.edit(action, FILE, None, 0) {
                    Some(edit) => self.repo.apply_hunk(&self.root, &edit).unwrap(),
                    None => return,
                }
            }
            panic!("{HUNKS_LEFT}");
        }
    }

    #[test_case(LAST_UNTERMINATED, [3, 0], LINE_ADDED_UNTERMINATED, [3, 1], LINE_ADDED_UNTERMINATED ; "a line after a last line without a newline")]
    #[test_case(&crlf(LAST_UNTERMINATED), [3, 0], "c", [1, 1], &crlf(LINE_ADDED_UNTERMINATED) ; "the target's crlf ending")]
    #[test_case(TERMINATED, [2, 1], LAST_CHANGED_UNTERMINATED, [2, 1], LAST_CHANGED_UNTERMINATED ; "a last line that loses its newline")]
    #[test_case(LINE_ADDED_UNTERMINATED, [2, 1], "B", [1, 1], "a\nB\nc" ; "a source line without a newline before more lines")]
    #[test_case("", [1, 0], TERMINATED, [1, 2], TERMINATED ; "into an empty text")]
    #[test_case(TERMINATED, [1, 2], "", [1, 0], "" ; "every line removed")]
    fn splice_keeps_every_line_ending(
        target: &str,
        replaced: [usize; 2],
        source: &str,
        taken: [usize; 2],
        expected: &str,
    ) {
        let spliced = splice(target, &replaced.into(), source, &taken.into()).unwrap();

        assert_eq!(spliced, expected, "{MOVED_WRONG}");
    }

    #[test_case([0, 1], [1, 1] ; "line zero")]
    #[test_case([2, 2], [1, 1] ; "past the target's end")]
    #[test_case([1, 1], [3, 0] ; "past the source's end")]
    fn splice_refuses_lines_outside_the_text(replaced: [usize; 2], taken: [usize; 2]) {
        let refused = splice(TERMINATED, &replaced.into(), "x", &taken.into());

        assert!(
            matches!(refused, Err(HunkError::OutOfRange)),
            "{NOT_REFUSED}"
        );
    }

    #[test_case(HunkAction::Stage, TWO_CHANGES, 0, FIRST_CHANGE ; "stage the first hunk")]
    #[test_case(HunkAction::Stage, TWO_CHANGES, 1, LAST_CHANGE ; "stage the last hunk")]
    #[test_case(HunkAction::Unstage, TWO_CHANGES, 0, LAST_CHANGE ; "unstage the first hunk")]
    #[test_case(HunkAction::Unstage, TWO_CHANGES, 1, FIRST_CHANGE ; "unstage the last hunk")]
    #[test_case(HunkAction::Revert, TWO_CHANGES, 0, LAST_CHANGE ; "revert the first hunk")]
    #[test_case(HunkAction::Revert, TWO_CHANGES, 1, FIRST_CHANGE ; "revert the last hunk")]
    #[test_case(HunkAction::Stage, ADDED_LINE, 0, ADDED_LINE ; "stage a pure add")]
    #[test_case(HunkAction::Stage, DELETED_LINE, 0, DELETED_LINE ; "stage a pure delete")]
    #[test_case(HunkAction::Revert, ADDED_LINE, 0, TWELVE ; "revert a pure add")]
    #[test_case(HunkAction::Unstage, DELETED_LINE, 0, TWELVE ; "unstage a pure delete")]
    fn a_hunk_moves_alone(action: HunkAction, changed: &str, nth: usize, expected: &str) {
        moves_alone(action, TWELVE, changed, nth, expected);
    }

    #[test_case(HunkAction::Stage, &crlf(TWELVE), &crlf(TWO_CHANGES), 1, &crlf(LAST_CHANGE) ; "stage crlf")]
    #[test_case(HunkAction::Revert, &crlf(TWELVE), &crlf(TWO_CHANGES), 0, &crlf(LAST_CHANGE) ; "revert crlf")]
    #[test_case(HunkAction::Stage, LAST_UNTERMINATED, LAST_CHANGED_UNTERMINATED, 0, LAST_CHANGED_UNTERMINATED ; "stage a last line without a newline")]
    #[test_case(HunkAction::Stage, LAST_UNTERMINATED, LINE_ADDED_UNTERMINATED, 0, LINE_ADDED_UNTERMINATED ; "stage a line after a last line without a newline")]
    #[test_case(HunkAction::Stage, TERMINATED, LAST_CHANGED_UNTERMINATED, 0, LAST_CHANGED_UNTERMINATED ; "stage a last line that lost its newline")]
    #[test_case(HunkAction::Unstage, LAST_UNTERMINATED, LAST_CHANGED_TERMINATED, 0, LAST_UNTERMINATED ; "unstage a newline added at the end")]
    #[test_case(HunkAction::Revert, TERMINATED, LAST_CHANGED_UNTERMINATED, 0, TERMINATED ; "revert a last line that lost its newline")]
    fn a_hunk_keeps_its_bytes(
        action: HunkAction,
        head: &str,
        changed: &str,
        nth: usize,
        expected: &str,
    ) {
        moves_alone(action, head, changed, nth, expected);
    }

    /// Moves hunk `nth` of `head` changed to `changed`, staged for
    /// [`HunkAction::Unstage`] and on disk otherwise.
    fn moves_alone(action: HunkAction, head: &str, changed: &str, nth: usize, expected: &str) {
        let staged = match action {
            HunkAction::Unstage => changed,
            HunkAction::Stage | HunkAction::Revert => head,
        };
        let fixture = Fixture::new(head, staged, changed);

        fixture.apply(action, FILE, None, nth);

        let moved = match action {
            HunkAction::Stage | HunkAction::Unstage => fixture.index(FILE),
            HunkAction::Revert => fixture.working(FILE),
        };
        assert_eq!(str::from_utf8(&moved).unwrap(), expected, "{MOVED_WRONG}");
    }

    #[test_case(HunkAction::Stage, TWELVE ; "stage")]
    #[test_case(HunkAction::Unstage, TWO_CHANGES ; "unstage")]
    #[test_case(HunkAction::Revert, TWELVE ; "revert")]
    fn a_hunk_refuses_an_index_another_write_staged_meanwhile(action: HunkAction, staged: &str) {
        let fixture = Fixture::new(TWELVE, staged, TWO_CHANGES);
        let edit = fixture.edit(action, FILE, None, 0).unwrap();
        let dir = fixture.tmp.path().to_owned();
        MEANWHILE.set(Some(Box::new(move || {
            fs::write(dir.join(FILE), ADDED_LINE).unwrap();
            git(&dir, &["add", FILE]);
        })));

        let refused = fixture.repo.apply_hunk(&fixture.root, &edit);

        assert!(matches!(refused, Err(HunkError::Stale)), "{NOT_STALE}");
        assert_eq!(fixture.index(FILE), ADDED_LINE.as_bytes(), "{OVERWRITTEN}");
        assert_eq!(
            fixture.working(FILE),
            ADDED_LINE.as_bytes(),
            "{FILE_OVERWRITTEN}"
        );
    }

    #[test]
    fn reverting_a_hunk_refuses_a_file_saved_meanwhile_and_keeps_it() {
        let fixture = Fixture::new(TWELVE, TWELVE, TWO_CHANGES);
        let edit = fixture.edit(HunkAction::Revert, FILE, None, 0).unwrap();
        let dir = fixture.tmp.path().to_owned();
        MEANWHILE.set(Some(Box::new(move || {
            fs::write(dir.join(FILE), ADDED_LINE).unwrap();
        })));

        let refused = fixture.repo.apply_hunk(&fixture.root, &edit);

        assert!(matches!(refused, Err(HunkError::Stale)), "{NOT_STALE}");
        assert_eq!(
            fixture.working(FILE),
            ADDED_LINE.as_bytes(),
            "{FILE_OVERWRITTEN}"
        );
    }

    #[test]
    fn a_hunk_refuses_a_path_conflicted_meanwhile_and_keeps_its_stages() {
        let fixture = Fixture::new(TWELVE, TWELVE, TWO_CHANGES);
        let edit = fixture.edit(HunkAction::Stage, FILE, None, 0).unwrap();
        let repo = fixture.repo.clone();
        MEANWHILE.set(Some(Box::new(move || {
            repo.record_conflict(FILE, CONFLICT_STAGES).unwrap();
        })));

        let refused = fixture.repo.apply_hunk(&fixture.root, &edit);

        assert!(matches!(refused, Err(HunkError::Stale)), "{NOT_STALE}");
        let conflict = fixture.repo.conflict_sides(FILE).unwrap().unwrap();
        assert_eq!(
            [conflict.base, conflict.current, conflict.incoming],
            CONFLICT_STAGES.map(|stage| stage.map(str::to_owned)),
            "{OVERWRITTEN}"
        );
    }

    #[test]
    fn unstaging_a_hunk_refuses_a_head_that_moved_meanwhile() {
        let fixture = Fixture::new(TWELVE, TWO_CHANGES, TWO_CHANGES);
        let edit = fixture.edit(HunkAction::Unstage, FILE, None, 0).unwrap();
        let dir = fixture.tmp.path().to_owned();
        MEANWHILE.set(Some(Box::new(move || {
            git(&dir, &["commit", "-q", "-m", "moved"]);
        })));

        let refused = fixture.repo.apply_hunk(&fixture.root, &edit);

        assert!(matches!(refused, Err(HunkError::Stale)), "{NOT_STALE}");
        assert_eq!(fixture.index(FILE), TWO_CHANGES.as_bytes(), "{OVERWRITTEN}");
    }

    #[cfg(unix)]
    #[test]
    fn reverting_a_hunk_over_a_file_another_program_holds_is_busy_and_keeps_it() {
        let fixture = Fixture::new(TWELVE, TWELVE, TWO_CHANGES);
        let edit = fixture.edit(HunkAction::Revert, FILE, None, 0).unwrap();
        let held = fs::File::open(fixture.tmp.path().join(FILE)).unwrap();
        held.lock().unwrap();

        let refused = fixture.repo.apply_hunk(&fixture.root, &edit);

        assert!(
            matches!(
                refused,
                Err(HunkError::File(Error::Save(SaveError::Busy(_))))
            ),
            "{refused:?}"
        );
        assert_eq!(
            fixture.working(FILE),
            TWO_CHANGES.as_bytes(),
            "{FILE_OVERWRITTEN}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reverting_a_hunk_keeps_the_file_executable() {
        let fixture = Fixture::committed(FILE, TWELVE);
        let path = fixture.tmp.path().join(FILE);
        fs::set_permissions(&path, fs::Permissions::from_mode(EXECUTABLE_MODE)).unwrap();
        git(fixture.tmp.path(), &["add", FILE]);
        fixture.write(FILE, TWO_CHANGES);

        fixture.apply(HunkAction::Revert, FILE, None, 0);

        assert_eq!(
            fixture.working(FILE),
            LAST_CHANGE.as_bytes(),
            "{MOVED_WRONG}"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & EXECUTABLE_MODE,
            EXECUTABLE_MODE,
            "{NOT_EXECUTABLE}"
        );
    }

    #[test]
    fn reverting_the_only_hunk_of_an_untracked_file_removes_it() {
        let fixture = Fixture::committed(MOVED, TWELVE);
        fixture.write(FILE, TERMINATED);

        fixture.apply(HunkAction::Revert, FILE, None, 0);

        assert!(!fixture.tmp.path().join(FILE).exists(), "{MOVED_WRONG}");
    }

    #[test]
    fn a_hunk_unstages_across_a_staged_rename() {
        let fixture = Fixture::committed(FILE, TWELVE);
        git(fixture.tmp.path(), &["mv", FILE, MOVED]);
        fixture.write(MOVED, TWO_CHANGES);
        git(fixture.tmp.path(), &["add", MOVED]);

        fixture.apply(HunkAction::Unstage, MOVED, Some(FILE), 0);

        assert_eq!(
            fixture.index(MOVED),
            LAST_CHANGE.as_bytes(),
            "{MOVED_WRONG}"
        );
    }

    #[test]
    fn a_hunk_stages_across_a_rename_on_disk() {
        let fixture = Fixture::committed(FILE, TWELVE);
        fs::remove_file(fixture.tmp.path().join(FILE)).unwrap();
        fixture.write(MOVED, TWO_CHANGES);

        fixture.apply(HunkAction::Stage, MOVED, Some(FILE), 0);

        assert_eq!(
            [fixture.index(FILE), fixture.index(MOVED)],
            [TWELVE, FIRST_CHANGE].map(|text| text.as_bytes().to_vec()),
            "{MOVED_WRONG}"
        );
    }

    #[test]
    fn unstaging_the_only_hunk_of_an_added_file_drops_its_entry() {
        let fixture = Fixture::committed(MOVED, TWELVE);
        fixture.write(FILE, TERMINATED);
        git(fixture.tmp.path(), &["add", FILE]);

        fixture.apply(HunkAction::Unstage, FILE, None, 0);

        assert!(
            fixture.repo.indexed_file(FILE).unwrap().is_none(),
            "{MOVED_WRONG}"
        );
    }

    #[test]
    fn staging_the_only_hunk_of_a_deleted_file_stages_the_deletion() {
        let fixture = Fixture::committed(FILE, TWELVE);
        fs::remove_file(fixture.tmp.path().join(FILE)).unwrap();

        fixture.apply(HunkAction::Stage, FILE, None, 0);

        assert!(
            fixture.repo.indexed_file(FILE).unwrap().is_none(),
            "{MOVED_WRONG}"
        );
    }

    #[test_case(|fixture| fixture.write(FILE, TWELVE) ; "the file on disk changed")]
    #[test_case(|fixture| git(fixture.tmp.path(), &["add", FILE]) ; "the index changed")]
    fn a_hunk_of_a_changed_diff_is_stale(change: fn(&Fixture)) {
        let fixture = Fixture::new(TWELVE, TWELVE, TWO_CHANGES);
        let edit = fixture.edit(HunkAction::Stage, FILE, None, 0).unwrap();
        change(&fixture);

        let refused = fixture.repo.apply_hunk(&fixture.root, &edit);

        assert!(matches!(refused, Err(HunkError::Stale)), "{NOT_STALE}");
    }

    #[test_case(TWELVE, TWO_CHANGES ; "two hunks")]
    #[test_case(&crlf(TWELVE), &crlf(TWO_CHANGES) ; "crlf")]
    #[test_case(LAST_UNTERMINATED, LINE_ADDED_UNTERMINATED ; "a line after a last line without a newline")]
    #[test_case(TERMINATED, LAST_CHANGED_UNTERMINATED ; "a last line that lost its newline")]
    #[test_case(TWELVE, "0\n1\n2\nthree\n4\n5\n6\n7\n8\n10\n11\n12\n13" ; "edits at both ends and in between")]
    #[test_case("", TWELVE ; "an empty file filled")]
    fn moving_every_hunk_moves_the_whole_file(head: &str, working: &str) {
        let fixture = Fixture::new(head, head, working);

        fixture.apply_all(HunkAction::Stage);
        assert_eq!(fixture.index(FILE), working.as_bytes(), "{NOT_ROUND_TRIP}");
        fixture.apply_all(HunkAction::Unstage);
        assert_eq!(fixture.index(FILE), head.as_bytes(), "{NOT_ROUND_TRIP}");
        fixture.apply_all(HunkAction::Revert);
        assert_eq!(fixture.working(FILE), head.as_bytes(), "{NOT_ROUND_TRIP}");
    }

    #[test]
    fn a_conflicted_file_is_refused() {
        let fixture = Fixture::new(TWELVE, TWELVE, TWO_CHANGES);
        let edit = fixture.edit(HunkAction::Stage, FILE, None, 0).unwrap();
        fixture
            .repo
            .record_conflict(FILE, [Some(TWELVE), Some(TWELVE), Some(TWO_CHANGES)])
            .unwrap();

        let refused = fixture.repo.apply_hunk(&fixture.root, &edit);

        assert!(
            matches!(refused, Err(HunkError::Conflicted)),
            "{NOT_REFUSED}"
        );
    }

    #[test]
    fn line_ranges_count_the_rows_of_each_side() {
        let fixture = Fixture::new(TWELVE, TWELVE, ADDED_LINE);

        let edit = fixture.edit(HunkAction::Stage, FILE, None, 0).unwrap();

        assert_eq!(
            [edit.before, edit.after],
            [
                LineRange { start: 4, len: 6 },
                LineRange { start: 4, len: 7 }
            ],
            "{MOVED_WRONG}"
        );
    }
}
