//! Comparing any two sides of the repository: a commit, or the working tree as
//! it is on disk, each read whole or at a folder or file inside it.
//!
//! The working tree is read as a tree of its own: `HEAD`'s tree with every
//! path `git status` reports overlaid from disk, its blobs kept in memory and
//! never written to the object database. Every side then diffs the same way,
//! renames and line counts included.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use gix::ObjectId;
use gix::Repository;
use gix::bstr::{BStr, ByteSlice};
use gix::index::entry::Mode;
use gix::object::tree::EntryKind;
use gix::revision::walk::Sorting;
use gix::status::Item as StatusItem;
use gix::status::tree_index::TrackRenames;
use gix::traverse::commit::simple::CommitTimeOrder;
use serde::Serialize;

use super::{
    BRANCH_PREFIX, BlobSides, COMPARE_BUDGET, Commit, CommitFiles, Comparison, MAX_DIVERGENCE,
    OPTION_PREFIX, REMOTE_PREFIX, Repo, ScmError, TAG_PREFIX, commit_of, entry_id, file_mode,
    is_repository, optional_blob, read_error, tree_files, untracked_files,
};
use crate::fs::confined::{self, Root};
use crate::fs::tree::GitMark;

/// The most commits a comparison lists, newest first.
pub const COMPARE_COMMITS: usize = 250;
pub const TOO_LARGE_TO_COMPARE: &str =
    "The working tree has too many or too large changes to compare. Compare commits instead";
pub const NOT_A_FOLDER: &str = "is a file. Pick a folder to compare folders";
pub const INVALID_REVISION: &str = "is not a branch, tag or commit name this can read";
const MAX_REVISION_SPEC: usize = 256;
/// What git reads as a path inside a revision (`main:src`) or as a search of
/// commit messages (`:/fix`), neither of which names a commit to compare.
const REVISION_PATH: char = ':';
const HEAD: &str = "HEAD";
const PATH_SEPARATOR: char = '/';
/// How many changed paths of the working tree one comparison reads.
const MAX_SNAPSHOT_FILES: usize = 10_000;
/// How many bytes of changed files one comparison of the working tree reads.
const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
const SNAPSHOT_LIMITS: SnapshotLimits = SnapshotLimits {
    files: MAX_SNAPSHOT_FILES,
    bytes: MAX_SNAPSHOT_BYTES,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RevisionKind {
    /// `HEAD` itself.
    Head,
    Branch,
    Remote,
    Tag,
    /// An id, or any other spec that names a commit rather than a ref.
    Commit,
}

/// The commit a revision spec names, and what named it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resolved {
    pub id: String,
    /// The ref's short name, or the spec as given for a commit.
    pub name: String,
    pub kind: RevisionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Side {
    /// A commit, by full or abbreviated id.
    Commit(String),
    /// The files on disk, tracked or untracked but not ignored.
    Working,
}

/// A side, at a path inside it: a folder for a listing, a file for its bytes,
/// and empty for the whole tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideAt {
    pub side: Side,
    pub path: String,
}

/// What `head` has that `base` lacks, newest first, and how the two stand.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CommitRange {
    pub commits: Vec<Commit>,
    /// Set when `commits` stops at [`COMPARE_COMMITS`].
    pub truncated: bool,
    /// Commits `head` has that `base` lacks, one past [`MAX_DIVERGENCE`] at
    /// most. `None` when counting them reads more than the budget allows.
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    pub merge_base: Option<String>,
}

struct SnapshotLimits {
    files: usize,
    bytes: u64,
}

enum OnDisk {
    Missing,
    /// A folder or special file, which a tree holds no blob for.
    Other,
    File(EntryKind, Vec<u8>),
}

impl Repo {
    /// The commit `spec` names: a ref by short or full name, peeled through
    /// tags, or anything else git reads as a commit. A full id is read as an
    /// id even where a ref has the same name, as git does.
    pub fn resolve_revision(&self, spec: &str) -> Result<Resolved, ScmError> {
        if !valid_revision_spec(spec) {
            return Err(ScmError::InvalidRevision(spec.to_owned()));
        }
        let repo = self.open()?;
        let unknown = || ScmError::UnknownCommit(spec.to_owned());
        let full_id = spec.len() == repo.object_hash().len_in_hex()
            && spec.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !full_id && let Ok(Some(mut reference)) = repo.try_find_reference(spec) {
            let id = reference.peel_to_commit().map_err(|_| unknown())?.id;
            let (name, kind) = match spec == HEAD {
                true => (HEAD.to_owned(), RevisionKind::Head),
                false => (
                    reference.name().shorten().to_string(),
                    revision_kind(reference.name().as_bstr()),
                ),
            };
            return Ok(Resolved {
                id: id.to_string(),
                name,
                kind,
            });
        }
        Ok(Resolved {
            id: commit_id(&repo, spec)?.to_string(),
            name: spec.to_owned(),
            kind: RevisionKind::Commit,
        })
    }

    /// The best common ancestor of two commits, `None` when they share no
    /// history.
    pub fn merge_base(&self, one: &str, two: &str) -> Result<Option<String>, ScmError> {
        let repo = self.open()?;
        let (one, two) = (commit_id(&repo, one)?, commit_id(&repo, two)?);
        Ok(repo
            .merge_base(one, two)
            .map_err(read_error)?
            .map(|id| id.to_string()))
    }

    /// Every path that differs from `old` to `new`, read at their paths, by
    /// full path: `relative` on the new side, and `from` where the old side's
    /// path is another, as across two folders or a rename.
    pub fn compare_files(&self, old: &SideAt, new: &SideAt) -> Result<CommitFiles, ScmError> {
        let repo = self.open()?.with_object_memory();
        let old_tree = self.tree_of(&repo, &old.side)?;
        let new_tree = match new.side == old.side {
            true => old_tree,
            false => self.tree_of(&repo, &new.side)?,
        };
        let mut listed = tree_files(
            &repo,
            &folder_at(&repo, old_tree, &old.path)?,
            &folder_at(&repo, new_tree, &new.path)?,
        )?;
        for file in &mut listed.files {
            let before = joined(
                &old.path,
                file.from.as_deref().unwrap_or(file.relative.as_str()),
            );
            file.relative = joined(&new.path, &file.relative);
            file.from = (file.mark != GitMark::Added && before != file.relative).then_some(before);
        }
        Ok(listed)
    }

    /// The commits `head` has and `base` lacks, newest first, and how far
    /// apart the two are.
    pub fn compare_commits(&self, base: &str, head: &str) -> Result<CommitRange, ScmError> {
        let repo = self.open()?;
        let (base, head) = (commit_id(&repo, base)?, commit_id(&repo, head)?);
        let mut commits = repo
            .rev_walk([head])
            .with_hidden([base])
            .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
            .all()
            .map_err(read_error)?
            .take(COMPARE_COMMITS + 1)
            .map(|info| commit_of(&repo, info.map_err(read_error)?.id))
            .collect::<Result<Vec<_>, ScmError>>()?;
        let truncated = commits.len() > COMPARE_COMMITS;
        commits.truncate(COMPARE_COMMITS);
        let commit_graph = repo.commit_graph_if_enabled().map_err(read_error)?;
        let apart = Comparison::new(
            repo.common_dir().to_owned(),
            repo.revision_graph(commit_graph.as_ref()),
            COMPARE_BUDGET,
        )
        .of(head, base)?;
        Ok(CommitRange {
            commits,
            truncated,
            ahead: apart.map(|apart| apart.left.min(MAX_DIVERGENCE + 1)),
            behind: apart.map(|apart| apart.right.min(MAX_DIVERGENCE + 1)),
            merge_base: repo
                .merge_base(base, head)
                .map_err(read_error)?
                .map(|id| id.to_string()),
        })
    }

    /// One file's bytes on each side, `None` for a side without it. The
    /// working side is read from disk, never from inside another repository.
    pub fn compare_bytes(&self, old: &SideAt, new: &SideAt) -> Result<BlobSides, ScmError> {
        let repo = self.open()?;
        Ok((self.bytes_at(&repo, old)?, self.bytes_at(&repo, new)?))
    }

    fn bytes_at(&self, repo: &Repository, at: &SideAt) -> Result<Option<Vec<u8>>, ScmError> {
        let Side::Commit(id) = &at.side else {
            return self.working_bytes(&at.path);
        };
        let mut tree = repo
            .find_commit(commit_id(repo, id)?)
            .map_err(read_error)?
            .tree()
            .map_err(read_error)?;
        optional_blob(repo, entry_id(&mut tree, &at.path)?)
    }

    fn working_bytes(&self, relative: &str) -> Result<Option<Vec<u8>>, ScmError> {
        relative
            .match_indices(PATH_SEPARATOR)
            .map(|(end, _)| &relative[..end])
            .chain([relative])
            .try_for_each(|prefix| self.refuse_repository(prefix))?;
        let root = Root::new(&self.workdir).map_err(read_error)?;
        match on_disk(&root, relative).map_err(|error| confined_error(error, ScmError::TooLarge))? {
            OnDisk::File(_, bytes) => Ok(Some(bytes)),
            OnDisk::Missing | OnDisk::Other => Ok(None),
        }
    }

    fn tree_of(&self, repo: &Repository, side: &Side) -> Result<ObjectId, ScmError> {
        match side {
            Side::Commit(id) => Ok(repo
                .find_commit(commit_id(repo, id)?)
                .map_err(read_error)?
                .tree_id()
                .map_err(read_error)?
                .detach()),
            Side::Working => self.working_tree(repo, &SNAPSHOT_LIMITS),
        }
    }

    /// The working tree as a tree in `repo`'s object memory, which must be
    /// enabled. A nested repository keeps what `HEAD` has for it.
    fn working_tree(
        &self,
        repo: &Repository,
        limits: &SnapshotLimits,
    ) -> Result<ObjectId, ScmError> {
        let platform = repo
            .status(gix::progress::Discard)
            .map_err(read_error)?
            .untracked_files(untracked_files(repo))
            .index_worktree_rewrites(None)
            .index_worktree_submodules(None)
            .tree_index_track_renames(TrackRenames::Disabled);
        let mut changed = BTreeSet::new();
        for item in platform.into_iter(None).map_err(read_error)? {
            let item = item.map_err(read_error)?;
            if matches!(&item, StatusItem::IndexWorktree(change) if is_repository(change)) {
                continue;
            }
            changed.insert(item.location().to_str_lossy().into_owned());
        }
        if changed.len() > limits.files {
            return Err(ScmError::TooLargeToCompare);
        }
        let root = Root::new(&self.workdir).map_err(read_error)?;
        let base = repo.head_tree_id_or_empty().map_err(read_error)?.detach();
        let mut editor = repo.edit_tree(base).map_err(read_error)?;
        let mut bytes = 0;
        for path in &changed {
            match on_disk(&root, path)
                .map_err(|error| confined_error(error, ScmError::TooLargeToCompare))?
            {
                OnDisk::Missing => {
                    editor.remove(path).map_err(read_error)?;
                }
                OnDisk::Other => {}
                OnDisk::File(kind, content) => {
                    bytes += content.len() as u64;
                    if bytes > limits.bytes {
                        return Err(ScmError::TooLargeToCompare);
                    }
                    let id = repo.write_blob(&content).map_err(read_error)?;
                    editor.upsert(path, kind, id).map_err(read_error)?;
                }
            }
        }
        Ok(editor.write().map_err(read_error)?.detach())
    }
}

/// Whether `spec` may name a revision to compare: no option, whitespace or
/// control character, and no `:`.
pub fn valid_revision_spec(spec: &str) -> bool {
    (1..=MAX_REVISION_SPEC).contains(&spec.len())
        && !spec.starts_with(OPTION_PREFIX)
        && !spec.chars().any(|character| {
            character.is_whitespace() || character.is_control() || character == REVISION_PATH
        })
}

fn revision_kind(full: &BStr) -> RevisionKind {
    if full.starts_with(BRANCH_PREFIX.as_bytes()) {
        RevisionKind::Branch
    } else if full.starts_with(REMOTE_PREFIX.as_bytes()) {
        RevisionKind::Remote
    } else if full.starts_with(TAG_PREFIX.as_bytes()) {
        RevisionKind::Tag
    } else {
        RevisionKind::Commit
    }
}

/// The commit `revision` names, through any tag.
pub(super) fn commit_id(repo: &Repository, revision: &str) -> Result<ObjectId, ScmError> {
    let unknown = || ScmError::UnknownCommit(revision.to_owned());
    Ok(repo
        .rev_parse_single(revision)
        .map_err(|_| unknown())?
        .object()
        .map_err(|_| unknown())?
        .peel_to_commit()
        .map_err(|_| unknown())?
        .id)
}

/// The folder at `path` in `tree`, the whole tree for an empty path.
fn folder_at<'repo>(
    repo: &'repo Repository,
    tree: ObjectId,
    path: &str,
) -> Result<gix::Tree<'repo>, ScmError> {
    let mut tree = repo.find_tree(tree).map_err(read_error)?;
    if path.is_empty() {
        return Ok(tree);
    }
    let entry = tree
        .peel_to_entry_by_path(Path::new(path))
        .map_err(read_error)?
        .ok_or_else(|| ScmError::NoSuchPath(path.to_owned()))?;
    if !entry.mode().is_tree() {
        return Err(ScmError::NotAFolder(path.to_owned()));
    }
    repo.find_tree(entry.id()).map_err(read_error)
}

fn joined(folder: &str, relative: &str) -> String {
    match folder.is_empty() {
        true => relative.to_owned(),
        false => format!("{folder}{PATH_SEPARATOR}{relative}"),
    }
}

/// What is on disk at `relative`, a link read as its target.
fn on_disk(root: &Root, relative: &str) -> Result<OnDisk, confined::Error> {
    let metadata = match fs::symlink_metadata(root.entry_path(relative, true)?) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(OnDisk::Missing),
        Err(error) => return Err(error.into()),
        Ok(metadata) => metadata,
    };
    let kind = match file_mode(&metadata) {
        Mode::SYMLINK => EntryKind::Link,
        _ if !metadata.is_file() => return Ok(OnDisk::Other),
        Mode::FILE_EXECUTABLE => EntryKind::BlobExecutable,
        _ => EntryKind::Blob,
    };
    let bytes = match kind {
        EntryKind::Link => root.read_link(relative),
        _ => root.read(relative),
    };
    match bytes {
        Ok(bytes) => Ok(OnDisk::File(kind, bytes)),
        Err(confined::Error::Io(error)) if error.kind() == ErrorKind::NotFound => {
            Ok(OnDisk::Missing)
        }
        Err(error) => Err(error),
    }
}

fn confined_error(error: confined::Error, too_large: ScmError) -> ScmError {
    match error {
        confined::Error::TooLarge => too_large,
        error => read_error(error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::process::Command;

    use gix::object::tree::EntryKind;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        COMPARE_COMMITS, HEAD, MAX_REVISION_SPEC, MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_FILES, Resolved,
        RevisionKind, Side, SideAt, SnapshotLimits, valid_revision_spec,
    };
    use crate::fs::tree::GitMark;
    use crate::scm::repo::{Repo, ScmError};

    const MAIN: &str = "main";
    const FEATURE: &str = "feature";
    const ORPHAN: &str = "orphan";
    const ORIGIN_MAIN: &str = "origin/main";
    const TAG: &str = "v1";
    const TREE_TAG: &str = "tree-tag";
    const PARENT_OF_MAIN: &str = "main~1";
    const UNKNOWN: &str = "no-such-branch";
    const TEST_AUTHOR: &str = "Workbench Test";
    const TEST_EMAIL: &str = "test@example.invalid";
    const TEST_TIME: &str = "1700000000 +0000";
    const NO_GLOBAL_CONFIG: &str = "no-global-gitconfig";
    const KEPT: &str = "kept.txt";
    const GONE: &str = "gone.txt";
    const MOVED: &str = "moved.txt";
    const RENAMED: &str = "renamed.txt";
    const UNTRACKED: &str = "untracked.txt";
    const IGNORED: &str = "ignored.log";
    const GITIGNORE: &str = ".gitignore";
    const IGNORE_RULE: &str = "*.log\n";
    const SCRIPT: &str = "run.sh";
    const LINK: &str = "link";
    const NESTED: &str = "nested";
    const NESTED_FILE: &str = "nested/inside.txt";
    const LEFT: &str = "left";
    const RIGHT: &str = "right";
    const SHARED: &str = "shared.txt";
    const ONLY_LEFT: &str = "only-left.txt";
    const ONLY_RIGHT: &str = "only-right.txt";
    const TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\n";
    const OTHER_TEXT: &str = "unrelated\n";
    const EDITED: &str = "one\ntwo\nthree\nfour\nfive\nSIX\n";
    const EXECUTABLE: u32 = 0o755;
    const ID_PREFIX: usize = 7;
    const WRONG_COMMIT: &str = "the spec resolved to another commit";
    const WRONG_FILES: &str = "the comparison lists other files than the sides differ by";
    const WRONG_REFUSAL: &str = "the comparison was not refused the way it should be";
    const MODE_LOST: &str = "the working tree snapshot lost the executable bit";

    #[derive(Clone, Copy)]
    enum Named {
        Spec(&'static str),
        ShortFirst,
        FullFirst,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Commit {
        First,
        Second,
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", dir.join(NO_GLOBAL_CONFIG))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", TEST_AUTHOR)
            .env("GIT_AUTHOR_EMAIL", TEST_EMAIL)
            .env("GIT_COMMITTER_NAME", TEST_AUTHOR)
            .env("GIT_COMMITTER_EMAIL", TEST_EMAIL)
            .env("GIT_AUTHOR_DATE", TEST_TIME)
            .env("GIT_COMMITTER_DATE", TEST_TIME)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn write(dir: &Path, relative: &str, contents: &str) {
        let path = dir.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn commit(dir: &Path, message: &str) -> String {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
        git(dir, &["rev-parse", HEAD])
    }

    /// `main` with two commits, the first tagged, and a remote-tracking
    /// branch at the second. Returns both commits.
    fn history() -> (TempDir, Repo, [String; 2]) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", MAIN]);
        write(dir, KEPT, TEXT);
        let first = commit(dir, "first");
        git(dir, &["tag", "-a", TAG, "-m", TAG]);
        git(dir, &["tag", TREE_TAG, &format!("{first}^{{tree}}")]);
        write(dir, KEPT, EDITED);
        let second = commit(dir, "second");
        git(
            dir,
            &[
                "update-ref",
                &format!("refs/remotes/{ORIGIN_MAIN}"),
                &second,
            ],
        );
        let repo = Repo::discover(dir).unwrap();
        (tmp, repo, [first, second])
    }

    fn listed(repo: &Repo, old: &SideAt, new: &SideAt) -> Vec<(String, Option<String>, GitMark)> {
        repo.compare_files(old, new)
            .unwrap()
            .files
            .into_iter()
            .map(|file| (file.relative, file.from, file.mark))
            .collect()
    }

    fn at(side: Side, path: &str) -> SideAt {
        SideAt {
            side,
            path: path.to_owned(),
        }
    }

    fn owned(path: &str) -> String {
        path.to_owned()
    }

    #[test_case(MAIN, true ; "branch")]
    #[test_case(ORIGIN_MAIN, true ; "remote_branch")]
    #[test_case("v1.0^{}", true ; "peeled_tag")]
    #[test_case("HEAD~2", true ; "ancestry")]
    #[test_case(&"a".repeat(MAX_REVISION_SPEC), true ; "longest")]
    #[test_case(&"a".repeat(MAX_REVISION_SPEC + 1), false ; "too_long")]
    #[test_case("", false ; "empty")]
    #[test_case("-n", false ; "option")]
    #[test_case("main branch", false ; "whitespace")]
    #[test_case("main\u{7}", false ; "control_character")]
    #[test_case("main:src", false ; "path_in_revision")]
    #[test_case(":/fix", false ; "message_search")]
    fn a_revision_spec_is_checked_before_git_reads_it(spec: &str, valid: bool) {
        assert_eq!(valid_revision_spec(spec), valid);
    }

    #[test_case(Named::Spec(HEAD), HEAD, RevisionKind::Head, Commit::Second ; "head")]
    #[test_case(Named::Spec(MAIN), MAIN, RevisionKind::Branch, Commit::Second ; "branch")]
    #[test_case(Named::Spec(ORIGIN_MAIN), ORIGIN_MAIN, RevisionKind::Remote, Commit::Second ; "remote_branch")]
    #[test_case(Named::Spec(TAG), TAG, RevisionKind::Tag, Commit::First ; "annotated_tag_peeled")]
    #[test_case(Named::Spec(PARENT_OF_MAIN), PARENT_OF_MAIN, RevisionKind::Commit, Commit::First ; "ancestry")]
    #[test_case(Named::ShortFirst, "", RevisionKind::Commit, Commit::First ; "abbreviated_id")]
    #[test_case(Named::FullFirst, "", RevisionKind::Commit, Commit::First ; "full_id")]
    fn a_spec_resolves_to_its_commit_and_what_named_it(
        named: Named,
        name: &str,
        kind: RevisionKind,
        expected: Commit,
    ) {
        let (_tmp, repo, [first, second]) = history();
        let spec = match named {
            Named::Spec(spec) => spec.to_owned(),
            Named::ShortFirst => first[..ID_PREFIX].to_owned(),
            Named::FullFirst => first.clone(),
        };
        let id = match expected {
            Commit::First => first,
            Commit::Second => second,
        };
        let name = match named {
            Named::Spec(_) => name.to_owned(),
            Named::ShortFirst | Named::FullFirst => spec.clone(),
        };

        assert_eq!(
            repo.resolve_revision(&spec).unwrap(),
            Resolved { id, name, kind },
            "{WRONG_COMMIT}"
        );
    }

    #[test_case(UNKNOWN, false ; "unknown")]
    #[test_case(TREE_TAG, false ; "tag_of_a_tree")]
    #[test_case("main:kept.txt", true ; "path_in_revision")]
    fn a_spec_that_names_no_commit_is_refused(spec: &str, invalid: bool) {
        let (_tmp, repo, _) = history();

        let refused = repo.resolve_revision(spec);

        assert!(
            match invalid {
                true => matches!(refused, Err(ScmError::InvalidRevision(_))),
                false => matches!(refused, Err(ScmError::UnknownCommit(_))),
            },
            "{WRONG_REFUSAL}: {refused:?}"
        );
    }

    #[test_case((); "diverged")]
    fn commits_are_what_head_has_and_base_lacks_newest_first(_: ()) {
        let (tmp, repo, [first, _]) = history();
        let dir = tmp.path();
        git(dir, &["switch", "-q", "-c", FEATURE, &first]);
        write(dir, ONLY_RIGHT, TEXT);
        let older = commit(dir, "older");
        write(dir, ONLY_RIGHT, EDITED);
        let newer = commit(dir, "newer");

        let range = repo.compare_commits(MAIN, FEATURE).unwrap();

        let ids: Vec<&str> = range
            .commits
            .iter()
            .map(|commit| commit.id.as_str())
            .collect();
        assert_eq!(ids, [newer.as_str(), older.as_str()]);
        assert_eq!(
            (range.ahead, range.behind, range.truncated),
            (Some(2), Some(1), false)
        );
        assert_eq!(range.merge_base, Some(first));
    }

    #[test_case((); "orphan")]
    fn unrelated_histories_have_no_merge_base(_: ()) {
        let (tmp, repo, _) = history();
        git(tmp.path(), &["switch", "-q", "--orphan", ORPHAN]);
        commit(tmp.path(), ORPHAN);

        let range = repo.compare_commits(MAIN, ORPHAN).unwrap();

        assert_eq!(range.merge_base, None);
        assert_eq!((range.ahead, range.behind), (Some(1), Some(2)));
    }

    #[test_case((); "one_past_the_cap")]
    fn a_long_range_lists_its_newest_commits_and_says_it_stopped(_: ()) {
        let (tmp, repo, _) = history();
        git(tmp.path(), &["switch", "-q", "-c", FEATURE]);
        let opened = gix::open(tmp.path()).unwrap();
        let tree = opened.head_tree_id().unwrap().detach();
        let who = gix::actor::SignatureRef {
            name: TEST_AUTHOR.into(),
            email: TEST_EMAIL.into(),
            time: TEST_TIME,
        };
        let mut parent = opened.head_id().unwrap().detach();
        for index in 0..=COMPARE_COMMITS {
            parent = opened
                .commit_as(who, who, HEAD, index.to_string(), tree, [parent])
                .unwrap()
                .detach();
        }

        let range = repo.compare_commits(MAIN, FEATURE).unwrap();

        assert_eq!(range.commits.len(), COMPARE_COMMITS);
        assert!(range.truncated);
        assert_eq!(range.ahead, Some(COMPARE_COMMITS + 1));
    }

    #[test_case((); "two_folders")]
    fn folders_compare_by_full_path_on_each_side(_: ()) {
        let (tmp, repo, _) = history();
        let dir = tmp.path();
        for folder in [LEFT, RIGHT] {
            write(dir, &format!("{folder}/{SHARED}"), TEXT);
        }
        write(dir, &format!("{RIGHT}/{SHARED}"), EDITED);
        write(dir, &format!("{LEFT}/{ONLY_LEFT}"), TEXT);
        write(dir, &format!("{RIGHT}/{ONLY_RIGHT}"), OTHER_TEXT);
        let id = commit(dir, "folders");

        let files = listed(
            &repo,
            &at(Side::Commit(id.clone()), LEFT),
            &at(Side::Commit(id), RIGHT),
        );

        assert_eq!(
            files,
            [
                (
                    format!("{RIGHT}/{ONLY_LEFT}"),
                    Some(format!("{LEFT}/{ONLY_LEFT}")),
                    GitMark::Deleted
                ),
                (format!("{RIGHT}/{ONLY_RIGHT}"), None, GitMark::Added),
                (
                    format!("{RIGHT}/{SHARED}"),
                    Some(format!("{LEFT}/{SHARED}")),
                    GitMark::Modified
                ),
            ],
            "{WRONG_FILES}"
        );
    }

    #[test_case(UNKNOWN, false ; "missing")]
    #[test_case(KEPT, true ; "file")]
    fn a_folder_compare_needs_a_folder_on_each_side(path: &str, exists: bool) {
        let (_tmp, repo, [first, _]) = history();

        let refused = repo.compare_files(&at(Side::Commit(first), path), &at(Side::Working, ""));

        assert!(
            match exists {
                true => matches!(refused, Err(ScmError::NotAFolder(_))),
                false => matches!(refused, Err(ScmError::NoSuchPath(_))),
            },
            "{WRONG_REFUSAL}: {refused:?}"
        );
    }

    /// `HEAD` holding [`KEPT`], [`GONE`], [`MOVED`], [`SCRIPT`] and the
    /// ignore rule, and a working tree that edits, deletes, renames, adds,
    /// ignores, links and marks executable.
    fn working() -> (TempDir, Repo, String) {
        let (tmp, repo, _) = history();
        let dir = tmp.path();
        for file in [GONE, MOVED, SCRIPT] {
            write(dir, file, &format!("{file}\n{TEXT}"));
        }
        write(dir, GITIGNORE, IGNORE_RULE);
        let head = commit(dir, "working base");
        write(dir, KEPT, TEXT);
        fs::remove_file(dir.join(GONE)).unwrap();
        git(dir, &["mv", MOVED, RENAMED]);
        write(dir, UNTRACKED, OTHER_TEXT);
        write(dir, IGNORED, TEXT);
        git(dir, &["init", "-q", NESTED]);
        write(dir, NESTED_FILE, TEXT);
        #[cfg(unix)]
        {
            symlink(KEPT, dir.join(LINK)).unwrap();
            fs::set_permissions(dir.join(SCRIPT), fs::Permissions::from_mode(EXECUTABLE)).unwrap();
        }
        (tmp, repo, head)
    }

    #[test_case((); "every_kind_of_change")]
    fn the_working_tree_compares_as_it_is_on_disk(_: ()) {
        let (_tmp, repo, head) = working();

        let files = listed(&repo, &at(Side::Commit(head), ""), &at(Side::Working, ""));

        let mut expected = vec![
            (owned(GONE), None, GitMark::Deleted),
            (owned(KEPT), None, GitMark::Modified),
            (owned(RENAMED), Some(owned(MOVED)), GitMark::Renamed),
            (owned(UNTRACKED), None, GitMark::Added),
        ];
        if cfg!(unix) {
            expected.insert(3, (owned(SCRIPT), None, GitMark::Modified));
        }
        assert_eq!(files, expected, "{WRONG_FILES}");
    }

    #[cfg(unix)]
    #[test_case((); "link_and_executable")]
    fn the_working_snapshot_keeps_links_and_the_executable_bit(_: ()) {
        let (_tmp, repo, _) = working();
        let memory = repo.open().unwrap().with_object_memory();

        let id = repo.working_tree(&memory, &super::SNAPSHOT_LIMITS).unwrap();

        let mut tree = memory.find_tree(id).unwrap();
        let mut kind = |path: &str| {
            tree.peel_to_entry_by_path(Path::new(path))
                .unwrap()
                .map(|entry| entry.mode().kind())
        };
        assert_eq!(kind(SCRIPT), Some(EntryKind::BlobExecutable), "{MODE_LOST}");
        assert_eq!(kind(LINK), Some(EntryKind::Link));
        assert_eq!(kind(IGNORED), None);
        let (_, link) = repo
            .compare_bytes(&at(Side::Working, LINK), &at(Side::Working, LINK))
            .unwrap();
        assert_eq!(link.as_deref(), Some(KEPT.as_bytes()));
    }

    #[test_case((); "inside_a_nested_repository")]
    fn a_working_file_inside_another_repository_is_refused(_: ()) {
        let (_tmp, repo, _) = working();

        let refused = repo.compare_bytes(&at(Side::Working, KEPT), &at(Side::Working, NESTED_FILE));

        assert!(
            matches!(refused, Err(ScmError::NestedRepository(_))),
            "{WRONG_REFUSAL}: {refused:?}"
        );
    }

    #[test_case(1, MAX_SNAPSHOT_BYTES ; "too_many_files")]
    #[test_case(MAX_SNAPSHOT_FILES, 1 ; "too_many_bytes")]
    fn a_working_tree_past_the_bounds_is_refused(files: usize, bytes: u64) {
        let (_tmp, repo, _) = working();
        let memory = repo.open().unwrap().with_object_memory();

        let refused = repo.working_tree(&memory, &SnapshotLimits { files, bytes });

        assert!(
            matches!(refused, Err(ScmError::TooLargeToCompare)),
            "{WRONG_REFUSAL}: {refused:?}"
        );
    }

    #[test_case((); "edited")]
    fn one_file_reads_from_each_side(_: ()) {
        let (_tmp, repo, [first, _]) = history();

        let sides = repo
            .compare_bytes(&at(Side::Commit(first), KEPT), &at(Side::Working, KEPT))
            .unwrap();

        assert_eq!(
            sides,
            (
                Some(TEXT.as_bytes().to_vec()),
                Some(EDITED.as_bytes().to_vec())
            )
        );
    }
}
