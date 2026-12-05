//! A conflicted path: what git's merge stages hold, which operation each side
//! comes from, and settling it.
//!
//! "Current" is stage 2, what `HEAD` holds, and "incoming" is stage 3, what
//! the operation brings in. A rebase replays the branch onto its upstream, so
//! there the upstream is current and the branch being rebased is incoming.

use std::fs;
use std::io::ErrorKind;

use gix::ObjectId;
use gix::Repository;
#[cfg(debug_assertions)]
use gix::bstr::BStr;
#[cfg(debug_assertions)]
use gix::index::entry::Flags;
use gix::index::entry::{Mode, Stage, Stat};
use gix::object::Kind;
use serde::{Deserialize, Serialize};

use super::{
    BRANCH_PREFIX, Basis, ID_LENGTH, IndexKind, IndexedFile, MERGE_HEAD, Repo, STASH_REF, ScmError,
    head_label, read_error, set_entry, write_error,
};
use crate::fs::confined::{self, MAX_FILE_BYTES, Root};
use crate::fs::read::SaveError;
use crate::fs::swap::{Replacement, Swap};
use crate::scm::engine::{Entry, EntryAt};

const REBASE_HEAD: &str = "REBASE_HEAD";
const CHERRY_PICK_HEAD: &str = "CHERRY_PICK_HEAD";
const REVERT_HEAD: &str = "REVERT_HEAD";
/// Where the two rebase backends keep their state.
const REBASE_DIRS: [&str; 2] = ["rebase-merge", "rebase-apply"];
const REBASE_ONTO: &str = "onto";
const REBASE_HEAD_NAME: &str = "head-name";
/// What git itself calls the side a stash brings back.
const STASHED: &str = "stashed changes";
const PARENT_OF: &str = "parent of ";
pub const STALE_CONFLICT: &str =
    "The conflict changed after it was read. Reload it and resolve again";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    /// Both sides edited a text file the base had.
    Text,
    /// Both sides added a text file the base did not have.
    AddedByBoth,
    /// Current deleted the file incoming edited.
    DeletedByUs,
    /// Incoming deleted the file current edited.
    DeletedByThem,
    /// A side that is not text: binary, past the size limit, a symlink or a
    /// submodule. It is settled by picking a side, never merged line by line.
    Binary,
}

impl ConflictKind {
    /// Whether the sides merge line by line.
    pub fn is_text(self) -> bool {
        matches!(self, Self::Text | Self::AddedByBoth)
    }
}

/// Who each side is, in words a reader recognises: a branch name where one
/// points at the commit, else its short hash.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictLabels {
    pub current: Option<String>,
    pub incoming: Option<String>,
    pub base: Option<String>,
}

/// The blob id of each stage, which a resolution names so that it never
/// settles a conflict that changed since it was read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictStages {
    pub base: Option<String>,
    pub current: Option<String>,
    pub incoming: Option<String>,
}

/// What git's merge stages hold for a conflicted path. A stage's text is
/// `None` where the stage is missing, a side that deleted the file or the
/// base of a file both sides added, and where it is not text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSides {
    pub kind: ConflictKind,
    pub base: Option<String>,
    pub current: Option<String>,
    pub incoming: Option<String>,
    pub stages: ConflictStages,
    pub labels: ConflictLabels,
}

/// What is on disk at a conflicted path: the file a resolution replaces, and
/// the hash a resolution names to show it saw that file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingResult {
    pub bytes: Vec<u8>,
    /// The file's git blob id.
    pub hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Current,
    Incoming,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Contents(String),
    Choice(Choice),
}

/// What the resolver read: a resolution applies only while both still hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Expected {
    pub stage_ids: ConflictStages,
    /// `None` where no file was on disk.
    pub result_hash: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("{STALE_CONFLICT}")]
    Stale,
    #[error(transparent)]
    Scm(#[from] ScmError),
    #[error(transparent)]
    File(#[from] confined::Error),
}

/// The operation that stopped on the conflict, and the commit it brings in.
enum Operation {
    Merge(ObjectId),
    Rebase(ObjectId),
    CherryPick(ObjectId),
    Revert(ObjectId),
    /// A stash applied onto changed files, which leaves no head of its own
    /// but keeps the stash.
    Stash,
}

/// One stage of a conflicted path.
#[derive(Clone, Copy)]
pub(super) struct StageEntry {
    pub id: ObjectId,
    pub mode: Mode,
}

/// Base, current and incoming, in that order.
pub(super) type Stages = [Option<StageEntry>; 3];

impl Repo {
    /// What each stage of a conflicted path holds, or `None` when the path is
    /// not conflicted.
    pub(in crate::scm) fn conflict_sides(
        &self,
        relative: &str,
    ) -> Result<Option<ConflictSides>, ScmError> {
        let repo = self.open()?;
        let stages = stages(&repo, relative)?;
        if stages.iter().all(Option::is_none) {
            return Ok(None);
        }
        Ok(Some(ConflictSides {
            stages: stage_ids(&stages),
            labels: labels(&repo),
            ..sides(&repo, &stages)?
        }))
    }

    /// The file on disk at `relative`, or `None` when there is none.
    pub fn working_result(
        &self,
        root: &Root,
        relative: &str,
    ) -> Result<Option<WorkingResult>, ResolveError> {
        let path = root.entry_path(relative)?;
        let bytes = match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(confined::Error::Io(error).into()),
            Ok(metadata) if metadata.file_type().is_symlink() => root.read_link(relative)?,
            Ok(_) => root.read(relative)?,
        };
        let hash = gix::objs::compute_hash(self.open()?.object_hash(), Kind::Blob, &bytes)
            .map_err(read_error)?
            .to_string();
        Ok(Some(WorkingResult { bytes, hash }))
    }

    /// Writes `resolution` to the file on disk and, with `stage`, records it
    /// in the index, which ends the conflict. Refuses with
    /// [`ResolveError::Stale`] unless the stages and the file on disk are
    /// still the ones `expected` names. A side is read in the git engine first,
    /// and the file is replaced while `index.lock` is held, only while `HEAD`,
    /// every stage and the file are still what they were then. An index that
    /// cannot be written puts the file back.
    pub fn resolve(
        &self,
        root: &Root,
        relative: &str,
        resolution: &Resolution,
        expected: &Expected,
        stage: bool,
    ) -> Result<(), ResolveError> {
        let repo = self.open()?;
        let basis = self.basis(&repo, &[relative])?;
        let stages = [Stage::Base, Stage::Ours, Stage::Theirs].map(|stage| {
            basis
                .stage(relative, stage)
                .map(|(id, mode)| StageEntry { id, mode })
        });
        let present = root.present(relative)?;
        let on_disk = self.working_result(root, relative)?.map(|file| file.hash);
        if stages.iter().all(Option::is_none)
            || stage_ids(&stages) != expected.stage_ids
            || on_disk != expected.result_hash
        {
            return Err(ResolveError::Stale);
        }
        let [_, current, incoming] = stages;
        let kept = match resolution {
            Resolution::Contents(text) => {
                let mode = current
                    .or(incoming)
                    .map(|stage| stage.mode)
                    .filter(|mode| *mode == Mode::FILE_EXECUTABLE)
                    .unwrap_or(Mode::FILE);
                Some(IndexedFile {
                    bytes: text.as_bytes().to_vec(),
                    kind: index_kind(mode),
                })
            }
            Resolution::Choice(Choice::Current) => current
                .map(|stage| self.stage_file(&basis, relative, EntryAt::Current, stage))
                .transpose()?,
            Resolution::Choice(Choice::Incoming) => incoming
                .map(|stage| self.stage_file(&basis, relative, EntryAt::Incoming, stage))
                .transpose()?,
            Resolution::Choice(Choice::Delete) => None,
        };
        let entry = match (stage, &kept) {
            (true, Some(file)) => Some((
                repo.write_blob(&file.bytes).map_err(write_error)?.detach(),
                file.kind.mode(),
                Stat::default(),
            )),
            _ => None,
        };
        let mut locked = self
            .lock_index(&repo, Some(&basis))
            .map_err(stale_when_changed)?;
        let swapped = root
            .swap(vec![Swap {
                relative: relative.to_owned(),
                expected: present,
                replacement: replacement(kept.as_ref()),
            }])
            .map_err(stale_when_file_changed)?;
        if stage {
            set_entry(&mut locked.index, relative, entry);
            locked.write()?;
        }
        swapped.keep();
        Ok(())
    }

    /// The file the stage `at` of `relative` holds, read in the git engine at `basis`, refused as
    /// stale unless that stage still holds `stage`'s blob.
    fn stage_file(
        &self,
        basis: &Basis,
        relative: &str,
        at: EntryAt,
        stage: StageEntry,
    ) -> Result<IndexedFile, ResolveError> {
        match self
            .entries(basis, &[(at, relative)], Some(MAX_FILE_BYTES))?
            .pop()
            .flatten()
        {
            Some(Entry {
                id,
                mode,
                bytes: Some(bytes),
            }) if id == stage.id => Ok(IndexedFile {
                bytes,
                kind: index_kind(mode),
            }),
            _ => Err(ResolveError::Stale),
        }
    }

    /// Leaves `relative` the way a merge that stopped on it does: no entry of
    /// its own in the index, and one for each of base, ours and theirs that
    /// `stages` has text for.
    #[cfg(debug_assertions)]
    pub fn record_conflict(
        &self,
        relative: &str,
        stages: [Option<&str>; 3],
    ) -> Result<(), ScmError> {
        let repo = self.open()?;
        let name: &BStr = relative.into();
        self.edit_index(&repo, |index| {
            index.remove_entries(|_, entry, _| entry == name);
            for (stage, text) in [Stage::Base, Stage::Ours, Stage::Theirs]
                .into_iter()
                .zip(stages)
            {
                let Some(text) = text else {
                    continue;
                };
                let id = repo
                    .write_blob(text)
                    .map_err(|error| ScmError::Write(error.to_string()))?
                    .detach();
                index.dangerously_push_entry(
                    Stat::default(),
                    id,
                    Flags::from_stage(stage),
                    Mode::FILE,
                    name,
                );
            }
            index.sort_entries();
            Ok(())
        })
    }
}

fn stages(repo: &Repository, relative: &str) -> Result<Stages, ScmError> {
    let index = repo.index_or_empty().map_err(read_error)?;
    Ok([Stage::Base, Stage::Ours, Stage::Theirs].map(|stage| {
        index
            .entry_by_path_and_stage(relative.into(), stage)
            .map(|entry| StageEntry {
                id: entry.id,
                mode: entry.mode,
            })
    }))
}

/// What `stages` hold as text and how they conflict, with no stage ids and
/// no labels.
pub(super) fn sides(repo: &Repository, stages: &Stages) -> Result<ConflictSides, ScmError> {
    let mut texts: [Option<String>; 3] = Default::default();
    for (text, stage) in texts.iter_mut().zip(stages) {
        if let Some(stage) = stage {
            *text = stage_text(repo, *stage)?;
        }
    }
    let not_text = stages
        .iter()
        .zip(&texts)
        .any(|(stage, text)| stage.is_some() && text.is_none());
    let kind = match stages {
        [_, None, _] => ConflictKind::DeletedByUs,
        [_, _, None] => ConflictKind::DeletedByThem,
        _ if not_text => ConflictKind::Binary,
        [None, ..] => ConflictKind::AddedByBoth,
        _ => ConflictKind::Text,
    };
    let [base, current, incoming] = texts;
    Ok(ConflictSides {
        kind,
        base,
        current,
        incoming,
        stages: ConflictStages::default(),
        labels: ConflictLabels::default(),
    })
}

fn stage_ids(stages: &Stages) -> ConflictStages {
    let [base, current, incoming] = stages.map(|stage| stage.map(|stage| stage.id.to_string()));
    ConflictStages {
        base,
        current,
        incoming,
    }
}

/// A stage's text, or `None` when it is not a regular file, is past the size
/// limit, or is not UTF-8 text.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn stage_text(repo: &Repository, stage: StageEntry) -> Result<Option<String>, ScmError> {
    if !matches!(stage.mode, Mode::FILE | Mode::FILE_EXECUTABLE)
        || repo.find_header(stage.id).map_err(read_error)?.size() > MAX_FILE_BYTES
    {
        return Ok(None);
    }
    let blob = repo.find_blob(stage.id).map_err(read_error)?;
    if blob.data.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(blob.data.clone()).ok())
}

pub(super) fn index_kind(mode: Mode) -> IndexKind {
    match mode {
        Mode::SYMLINK => IndexKind::Symlink,
        Mode::FILE_EXECUTABLE => IndexKind::Executable,
        _ => IndexKind::File,
    }
}

/// What takes the place of the file on disk: `file`, or no file at all.
fn replacement(file: Option<&IndexedFile>) -> Replacement<'_> {
    let Some(file) = file else {
        return Replacement::Missing;
    };
    match file.kind {
        IndexKind::Symlink => Replacement::Symlink(file.bytes.clone()),
        IndexKind::Executable | IndexKind::File => Replacement::File {
            contents: Box::new(file.bytes.as_slice()),
            executable: matches!(file.kind, IndexKind::Executable),
        },
    }
}

/// [`ResolveError::Stale`] for a write refused because the index changed since it was read.
fn stale_when_changed(error: ScmError) -> ResolveError {
    match error {
        ScmError::Changed(_) => ResolveError::Stale,
        error => error.into(),
    }
}

/// [`ResolveError::Stale`] for a file on disk that changed since it was read.
fn stale_when_file_changed(error: confined::Error) -> ResolveError {
    match error {
        confined::Error::Save(SaveError::Stale(_)) => ResolveError::Stale,
        error => error.into(),
    }
}

fn operation(repo: &Repository) -> Option<Operation> {
    let head = |name: &str| {
        repo.find_reference(name)
            .ok()?
            .try_id()
            .map(|id| id.detach())
    };
    head(REBASE_HEAD)
        .map(Operation::Rebase)
        .or_else(|| head(MERGE_HEAD).map(Operation::Merge))
        .or_else(|| head(CHERRY_PICK_HEAD).map(Operation::CherryPick))
        .or_else(|| head(REVERT_HEAD).map(Operation::Revert))
        .or_else(|| head(STASH_REF).map(|_| Operation::Stash))
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn labels(repo: &Repository) -> ConflictLabels {
    let current = head_label(repo);
    let Some(operation) = operation(repo) else {
        return ConflictLabels {
            current,
            ..ConflictLabels::default()
        };
    };
    match operation {
        Operation::Merge(id) => ConflictLabels {
            current,
            incoming: Some(commit_label(repo, id)),
            base: repo
                .head_id()
                .ok()
                .and_then(|head| repo.merge_base(head, id).ok().flatten())
                .map(|base| short(base.detach())),
        },
        Operation::Rebase(id) => ConflictLabels {
            current: rebase_state(repo, REBASE_ONTO)
                .and_then(|onto| ObjectId::from_hex(onto.as_bytes()).ok())
                .map(|onto| commit_label(repo, onto))
                .or(current),
            incoming: rebase_state(repo, REBASE_HEAD_NAME)
                .and_then(|name| name.strip_prefix(BRANCH_PREFIX).map(str::to_owned))
                .or_else(|| Some(short(id))),
            base: parent(repo, id).map(short),
        },
        Operation::CherryPick(id) => ConflictLabels {
            current,
            incoming: Some(commit_label(repo, id)),
            base: parent(repo, id).map(short),
        },
        Operation::Revert(id) => ConflictLabels {
            current,
            incoming: Some(format!("{PARENT_OF}{}", short(id))),
            base: Some(short(id)),
        },
        Operation::Stash => ConflictLabels {
            current,
            incoming: Some(STASHED.to_owned()),
            base: None,
        },
    }
}

/// One line of a rebase backend's state, such as the commit it rebases onto.
fn rebase_state(repo: &Repository, name: &str) -> Option<String> {
    REBASE_DIRS.iter().find_map(|dir| {
        let text = fs::read_to_string(repo.git_dir().join(dir).join(name)).ok()?;
        Some(text.trim().to_owned())
    })
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn parent(repo: &Repository, id: ObjectId) -> Option<ObjectId> {
    let commit = repo.find_commit(id).ok()?;
    commit.parent_ids().next().map(|parent| parent.detach())
}

/// The local branch whose tip is `id`, or its short hash when no branch
/// points at it.
fn commit_label(repo: &Repository, id: ObjectId) -> String {
    repo.references()
        .ok()
        .and_then(|references| {
            references
                .local_branches()
                .ok()?
                .flatten()
                .find(|branch| branch.try_id().is_some_and(|tip| tip == id))
                .map(|branch| branch.name().shorten().to_string())
        })
        .unwrap_or_else(|| short(id))
}

pub(super) fn short(id: ObjectId) -> String {
    id.to_hex_with_len(ID_LENGTH).to_string()
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Output};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Choice, ConflictKind, ConflictLabels, ConflictStages, Expected, ID_LENGTH, Repo,
        Resolution, ResolveError, STASHED, ScmError,
    };
    #[cfg(unix)]
    use crate::fs::confined::Error;
    use crate::fs::confined::Root;
    #[cfg(unix)]
    use crate::fs::read::SaveError;
    use crate::scm::repo::{FAIL_INDEX_WRITE, INDEX_WRITE_FAILED, MEANWHILE};

    const FILE: &str = "file.txt";
    const MAIN: &str = "main";
    const FEATURE: &str = "feature";
    const BASE_TEXT: &str = "one\ntwo\nthree\n";
    const CURRENT_TEXT: &str = "one\ncurrent\nthree\n";
    const INCOMING_TEXT: &str = "one\nincoming\nthree\n";
    const RESOLVED_TEXT: &str = "one\nresolved\nthree\n";
    const BASE_BYTES: &[u8] = b"\0base";
    const CURRENT_BYTES: &[u8] = b"\0current";
    const INCOMING_BYTES: &[u8] = b"\0incoming";
    const TEST_AUTHOR: &str = "Workbench Test";
    const TEST_EMAIL: &str = "test@example.invalid";
    const TEST_DATE: &str = "1700000000 +0000";
    const NO_GLOBAL_CONFIG: &str = "no-global-gitconfig";
    const DID_NOT_CONFLICT: &str = "the fixture operation was meant to stop on a conflict";
    const WRONG_KIND: &str = "the conflict is not classified the way git recorded it";
    const WRONG_TEXTS: &str = "the conflict does not read back each stage's text";
    const WRONG_LABELS: &str = "the labels do not name current and incoming for the operation";
    const NOT_RESOLVED: &str = "a staged resolution must end the conflict";
    const WRONG_RESULT: &str = "the file on disk is not what the resolution chose";
    const NOT_STALE: &str = "a resolution of a conflict that changed must be refused as stale";
    const NOT_KEPT: &str = "a refused resolution must leave the file and every stage as they were";
    const SAVED_TEXT: &str = "one\nsaved meanwhile\nthree\n";
    const SWAPPED_STAGES: [Option<&str>; 3] =
        [Some(BASE_TEXT), Some(INCOMING_TEXT), Some(CURRENT_TEXT)];
    /// `.git` and [`FILE`].
    const CHECKOUT_ENTRIES: usize = 2;
    #[cfg(unix)]
    const EXECUTABLE_MODE: u32 = 0o755;
    #[cfg(unix)]
    const EXECUTABLE_BITS: u32 = 0o111;

    #[derive(Clone, Copy)]
    enum Operation {
        Merge,
        Rebase,
        CherryPick,
    }

    #[derive(Clone, Copy)]
    enum Edit {
        Text,
        DeleteModify,
        Binary,
    }

    impl Edit {
        fn write(self, dir: &Path, side: &[u8], text: &str) {
            match self {
                Self::Binary => fs::write(dir.join(FILE), side).unwrap(),
                Self::Text | Self::DeleteModify => fs::write(dir.join(FILE), text).unwrap(),
            }
        }
    }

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
            .unwrap()
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = run(dir, args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }

    /// `main` and `feature` both changed [`FILE`] since the commit they share,
    /// and `operation` stopped on it with `main`'s side current. Returns the
    /// shared commit's short hash.
    fn conflicted(operation: Operation, edit: Edit) -> (TempDir, Repo, String) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", MAIN]);
        edit.write(dir, BASE_BYTES, BASE_TEXT);
        commit(dir, "base");
        let base = git(dir, &["rev-parse", &format!("--short={ID_LENGTH}"), "HEAD"]);
        git(dir, &["checkout", "-q", "-b", FEATURE]);
        edit.write(dir, INCOMING_BYTES, INCOMING_TEXT);
        commit(dir, "incoming");
        git(dir, &["checkout", "-q", MAIN]);
        match edit {
            Edit::DeleteModify => fs::remove_file(dir.join(FILE)).unwrap(),
            _ => edit.write(dir, CURRENT_BYTES, CURRENT_TEXT),
        }
        commit(dir, "current");
        let stopped = match operation {
            Operation::Merge => run(dir, &["merge", "-q", FEATURE]),
            Operation::CherryPick => run(dir, &["cherry-pick", FEATURE]),
            Operation::Rebase => {
                git(dir, &["checkout", "-q", FEATURE]);
                run(dir, &["rebase", "-q", MAIN])
            }
        };
        assert!(!stopped.status.success(), "{DID_NOT_CONFLICT}");
        let repo = Repo::discover(dir).unwrap();
        (tmp, repo, base)
    }

    fn expected(repo: &Repo, root: &Root) -> Expected {
        Expected {
            stage_ids: repo.conflict_sides(FILE).unwrap().unwrap().stages,
            result_hash: repo
                .working_result(root, FILE)
                .unwrap()
                .map(|file| file.hash),
        }
    }

    fn resolve(repo: &Repo, root: &Root, resolution: Resolution, stage: bool) {
        let expected = expected(repo, root);
        repo.resolve(root, FILE, &resolution, &expected, stage)
            .unwrap();
    }

    #[test_case(Operation::Merge ; "merge")]
    #[test_case(Operation::Rebase ; "rebase")]
    #[test_case(Operation::CherryPick ; "cherry pick")]
    fn current_is_head_and_incoming_what_the_operation_brings(operation: Operation) {
        let (_tmp, repo, base) = conflicted(operation, Edit::Text);
        let sides = repo.conflict_sides(FILE).unwrap().expect(DID_NOT_CONFLICT);

        assert_eq!(sides.kind, ConflictKind::Text, "{WRONG_KIND}");
        assert_eq!(
            [sides.base, sides.current, sides.incoming],
            [BASE_TEXT, CURRENT_TEXT, INCOMING_TEXT].map(|text| Some(text.to_owned())),
            "{WRONG_TEXTS}"
        );
        assert_eq!(
            sides.labels,
            ConflictLabels {
                current: Some(MAIN.to_owned()),
                incoming: Some(FEATURE.to_owned()),
                base: Some(base),
            },
            "{WRONG_LABELS}"
        );
    }

    #[test_case(Operation::Merge, Edit::DeleteModify, ConflictKind::DeletedByUs ; "merge of an edit to a file deleted here")]
    #[test_case(Operation::Rebase, Edit::DeleteModify, ConflictKind::DeletedByUs ; "rebase onto a deletion")]
    #[test_case(Operation::CherryPick, Edit::DeleteModify, ConflictKind::DeletedByUs ; "cherry pick of an edit to a deleted file")]
    #[test_case(Operation::Merge, Edit::Binary, ConflictKind::Binary ; "merge of a binary file")]
    #[test_case(Operation::Rebase, Edit::Binary, ConflictKind::Binary ; "rebase of a binary file")]
    #[test_case(Operation::CherryPick, Edit::Binary, ConflictKind::Binary ; "cherry pick of a binary file")]
    fn a_conflict_that_is_not_text_says_why(operation: Operation, edit: Edit, kind: ConflictKind) {
        let (_tmp, repo, _) = conflicted(operation, edit);
        let sides = repo.conflict_sides(FILE).unwrap().expect(DID_NOT_CONFLICT);

        assert_eq!(sides.kind, kind, "{WRONG_KIND}");
        assert!(!sides.kind.is_text(), "{WRONG_KIND}");
        assert_eq!(sides.current, None, "{WRONG_TEXTS}");
        let incoming = match edit {
            Edit::Binary => None,
            _ => Some(INCOMING_TEXT.to_owned()),
        };
        assert_eq!(sides.incoming, incoming, "{WRONG_TEXTS}");
    }

    #[test]
    fn a_stash_that_conflicts_is_the_incoming_side() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", MAIN]);
        fs::write(dir.join(FILE), BASE_TEXT).unwrap();
        commit(dir, "base");
        fs::write(dir.join(FILE), INCOMING_TEXT).unwrap();
        git(dir, &["stash", "-q"]);
        fs::write(dir.join(FILE), CURRENT_TEXT).unwrap();
        commit(dir, "current");
        assert!(
            !run(dir, &["stash", "pop", "-q"]).status.success(),
            "{DID_NOT_CONFLICT}"
        );

        let labels = Repo::discover(dir)
            .unwrap()
            .conflict_sides(FILE)
            .unwrap()
            .expect(DID_NOT_CONFLICT)
            .labels;
        assert_eq!(
            (labels.current.as_deref(), labels.incoming.as_deref()),
            (Some(MAIN), Some(STASHED)),
            "{WRONG_LABELS}"
        );
    }

    #[test_case(Resolution::Contents(RESOLVED_TEXT.to_owned()), Some(RESOLVED_TEXT) ; "edited contents")]
    #[test_case(Resolution::Choice(Choice::Current), Some(CURRENT_TEXT) ; "current")]
    #[test_case(Resolution::Choice(Choice::Incoming), Some(INCOMING_TEXT) ; "incoming")]
    #[test_case(Resolution::Choice(Choice::Delete), None ; "delete")]
    fn a_staged_resolution_ends_the_conflict(resolution: Resolution, result: Option<&str>) {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::Text);
        let root = Root::new(tmp.path()).unwrap();

        resolve(&repo, &root, resolution, true);

        assert_eq!(repo.conflict_sides(FILE).unwrap(), None, "{NOT_RESOLVED}");
        let on_disk = fs::read_to_string(tmp.path().join(FILE)).ok();
        assert_eq!(on_disk.as_deref(), result, "{WRONG_RESULT}");
        let indexed = repo
            .indexed_file(FILE)
            .unwrap()
            .map(|file| String::from_utf8(file.bytes).unwrap());
        assert_eq!(indexed, on_disk, "{NOT_RESOLVED}");
    }

    #[test_case(Choice::Current, None ; "keep the deletion")]
    #[test_case(Choice::Incoming, Some(INCOMING_TEXT.as_bytes()) ; "keep the edit")]
    fn a_deleted_side_is_settled_by_picking_one(choice: Choice, result: Option<&[u8]>) {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::DeleteModify);
        let root = Root::new(tmp.path()).unwrap();

        resolve(&repo, &root, Resolution::Choice(choice), true);

        assert_eq!(repo.conflict_sides(FILE).unwrap(), None, "{NOT_RESOLVED}");
        assert_eq!(
            fs::read(tmp.path().join(FILE)).ok().as_deref(),
            result,
            "{WRONG_RESULT}"
        );
    }

    #[test]
    fn a_binary_side_is_written_byte_for_byte() {
        let (tmp, repo, _) = conflicted(Operation::Rebase, Edit::Binary);
        let root = Root::new(tmp.path()).unwrap();

        resolve(&repo, &root, Resolution::Choice(Choice::Incoming), true);

        assert_eq!(
            fs::read(tmp.path().join(FILE)).unwrap(),
            INCOMING_BYTES,
            "{WRONG_RESULT}"
        );
        assert_eq!(repo.conflict_sides(FILE).unwrap(), None, "{NOT_RESOLVED}");
    }

    #[test]
    fn an_unstaged_resolution_leaves_the_conflict_open() {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::Text);
        let root = Root::new(tmp.path()).unwrap();

        resolve(
            &repo,
            &root,
            Resolution::Contents(RESOLVED_TEXT.to_owned()),
            false,
        );

        assert_eq!(
            fs::read_to_string(tmp.path().join(FILE)).unwrap(),
            RESOLVED_TEXT,
            "{WRONG_RESULT}"
        );
        assert!(
            repo.conflict_sides(FILE).unwrap().is_some(),
            "{NOT_RESOLVED}"
        );
    }

    #[test_case(|_, expected| expected.stage_ids.incoming = None ; "other stages")]
    #[test_case(|tmp, _| fs::write(tmp.join(FILE), RESOLVED_TEXT).unwrap() ; "the file changed on disk")]
    #[test_case(|tmp, _| { git(tmp, &["add", FILE]); } ; "already resolved")]
    fn a_resolution_of_a_changed_conflict_is_stale(change: fn(&Path, &mut Expected)) {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::Text);
        let root = Root::new(tmp.path()).unwrap();
        let mut expected = expected(&repo, &root);
        change(tmp.path(), &mut expected);

        let refused = repo.resolve(
            &root,
            FILE,
            &Resolution::Choice(Choice::Current),
            &expected,
            true,
        );

        assert!(matches!(refused, Err(ResolveError::Stale)), "{NOT_STALE}");
    }

    #[cfg(unix)]
    #[test]
    fn a_resolution_over_a_file_another_program_holds_is_busy_and_keeps_it() {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::Text);
        let root = Root::new(tmp.path()).unwrap();
        let expected = expected(&repo, &root);
        let on_disk = fs::read(tmp.path().join(FILE)).unwrap();
        let stages = stage_ids(&repo);
        let held = fs::File::open(tmp.path().join(FILE)).unwrap();
        held.lock().unwrap();

        let refused = repo.resolve(
            &root,
            FILE,
            &Resolution::Choice(Choice::Incoming),
            &expected,
            true,
        );

        assert!(
            matches!(
                refused,
                Err(ResolveError::File(Error::Save(SaveError::Busy(_))))
            ),
            "{refused:?}"
        );
        assert_eq!(
            fs::read(tmp.path().join(FILE)).unwrap(),
            on_disk,
            "{NOT_KEPT}"
        );
        assert_eq!(stage_ids(&repo), stages, "{NOT_KEPT}");
    }

    #[cfg(unix)]
    #[test_case(Choice::Current, false ; "current")]
    #[test_case(Choice::Incoming, true ; "incoming")]
    fn a_side_keeps_its_executable_bit(choice: Choice, executable: bool) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", MAIN]);
        fs::write(dir.join(FILE), BASE_TEXT).unwrap();
        commit(dir, "base");
        git(dir, &["checkout", "-q", "-b", FEATURE]);
        fs::write(dir.join(FILE), INCOMING_TEXT).unwrap();
        fs::set_permissions(dir.join(FILE), fs::Permissions::from_mode(EXECUTABLE_MODE)).unwrap();
        commit(dir, "incoming");
        git(dir, &["checkout", "-q", MAIN]);
        fs::write(dir.join(FILE), CURRENT_TEXT).unwrap();
        commit(dir, "current");
        assert!(
            !run(dir, &["merge", "-q", FEATURE]).status.success(),
            "{DID_NOT_CONFLICT}"
        );
        let repo = Repo::discover(dir).unwrap();

        resolve(
            &repo,
            &Root::new(dir).unwrap(),
            Resolution::Choice(choice),
            true,
        );

        let mode = fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & EXECUTABLE_BITS != 0, executable, "{WRONG_RESULT}");
    }

    fn stage_ids(repo: &Repo) -> Option<ConflictStages> {
        repo.conflict_sides(FILE).unwrap().map(|sides| sides.stages)
    }

    #[test_case(Resolution::Choice(Choice::Current) ; "current")]
    #[test_case(Resolution::Choice(Choice::Incoming) ; "incoming")]
    #[test_case(Resolution::Contents(RESOLVED_TEXT.to_owned()) ; "edited contents")]
    fn a_resolution_refuses_a_file_saved_meanwhile_and_keeps_it(resolution: Resolution) {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::Text);
        let root = Root::new(tmp.path()).unwrap();
        let expected = expected(&repo, &root);
        let stages = stage_ids(&repo);
        let dir = tmp.path().to_owned();
        MEANWHILE.set(Some(Box::new(move || {
            fs::write(dir.join(FILE), SAVED_TEXT).unwrap();
        })));

        let refused = repo.resolve(&root, FILE, &resolution, &expected, true);

        assert!(matches!(refused, Err(ResolveError::Stale)), "{NOT_STALE}");
        assert_eq!(
            fs::read_to_string(tmp.path().join(FILE)).unwrap(),
            SAVED_TEXT,
            "{NOT_KEPT}"
        );
        assert_eq!(stage_ids(&repo), stages, "{NOT_KEPT}");
    }

    #[test_case(Choice::Current ; "current")]
    #[test_case(Choice::Incoming ; "incoming")]
    fn a_resolution_refuses_stages_recorded_meanwhile_and_keeps_the_file(choice: Choice) {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::Text);
        let root = Root::new(tmp.path()).unwrap();
        let expected = expected(&repo, &root);
        let on_disk = fs::read(tmp.path().join(FILE)).unwrap();
        let other = repo.clone();
        MEANWHILE.set(Some(Box::new(move || {
            other.record_conflict(FILE, SWAPPED_STAGES).unwrap();
        })));

        let refused = repo.resolve(&root, FILE, &Resolution::Choice(choice), &expected, true);

        assert!(matches!(refused, Err(ResolveError::Stale)), "{NOT_STALE}");
        assert_eq!(
            fs::read(tmp.path().join(FILE)).unwrap(),
            on_disk,
            "{NOT_KEPT}"
        );
        let sides = repo.conflict_sides(FILE).unwrap().unwrap();
        assert_eq!(
            [sides.base, sides.current, sides.incoming],
            SWAPPED_STAGES.map(|stage| stage.map(str::to_owned)),
            "{NOT_KEPT}"
        );
    }

    #[test_case(Resolution::Choice(Choice::Current) ; "current")]
    #[test_case(Resolution::Choice(Choice::Incoming) ; "incoming")]
    #[test_case(Resolution::Choice(Choice::Delete) ; "delete")]
    #[test_case(Resolution::Contents(RESOLVED_TEXT.to_owned()) ; "edited contents")]
    fn a_resolution_whose_index_cannot_be_written_puts_the_file_back(resolution: Resolution) {
        let (tmp, repo, _) = conflicted(Operation::Merge, Edit::Text);
        let root = Root::new(tmp.path()).unwrap();
        let expected = expected(&repo, &root);
        let on_disk = fs::read(tmp.path().join(FILE)).unwrap();
        let stages = stage_ids(&repo);
        FAIL_INDEX_WRITE.set(true);

        let refused = repo.resolve(&root, FILE, &resolution, &expected, true);

        assert!(
            matches!(&refused, Err(ResolveError::Scm(ScmError::Write(message))) if message == INDEX_WRITE_FAILED),
            "{refused:?}"
        );
        assert_eq!(
            fs::read(tmp.path().join(FILE)).unwrap(),
            on_disk,
            "{NOT_KEPT}"
        );
        assert_eq!(stage_ids(&repo), stages, "{NOT_KEPT}");
        assert_eq!(
            fs::read_dir(tmp.path()).unwrap().count(),
            CHECKOUT_ENTRIES,
            "{NOT_KEPT}"
        );
    }
}
