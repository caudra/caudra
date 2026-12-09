//! Comparing any two sides of the repository: a commit, or the working tree as
//! it is on disk, each read whole or at a folder or file inside it.
//!
//! The working tree is read as a tree of its own: `HEAD`'s tree with every
//! path `git status` reports overlaid from disk, its blobs kept in memory and
//! never written to the object database. Every side then diffs the same way,
//! renames and line counts included.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use gix::ObjectId;
use gix::Repository;
use gix::bstr::{BStr, BString, ByteSlice};
use gix::fs::Capabilities;
use gix::index::entry::Mode;
use gix::object::tree::EntryKind;
use gix::progress::Discard;
use gix::revision::walk::Sorting;
use gix::status::Item as StatusItem;
use gix::status::UntrackedFiles;
use gix::status::tree_index::TrackRenames;
use gix::traverse::commit::simple::CommitTimeOrder;
use serde::{Deserialize, Serialize};

use super::merge::without_external_programs;
use super::{
    BRANCH_PREFIX, BlobSides, COMPARE_BUDGET, Commit, CommitFiles, Comparison, MAX_DIVERGENCE,
    OPTION_PREFIX, REMOTE_PREFIX, Repo, ScmError, TAG_PREFIX, commit_of, entry_id, file_mode,
    is_repository, lineage_of, optional_blob, read_error, tree_files,
};
use crate::fs::confined::{self, Root};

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
/// What git reads as a search of the messages of the commits a revision
/// reaches (`main^{/fix}`), a walk of its whole history.
const MESSAGE_SEARCH: &str = "^{/";
const HEAD: &str = "HEAD";
const PATH_SEPARATOR: char = '/';
const GIT_DIR: &str = ".git";
/// What makes a pathspec name a folder from the worktree's root as written.
const TOP_LITERAL: &str = ":(top,literal)";
/// How many changed paths of the working tree one comparison reads.
const MAX_SNAPSHOT_FILES: usize = 10_000;
/// How many bytes of changed files one comparison of the working tree reads.
const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
const SNAPSHOT_LIMITS: SnapshotLimits = SnapshotLimits {
    files: MAX_SNAPSHOT_FILES,
    bytes: MAX_SNAPSHOT_BYTES,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RevisionKind {
    Head,
    Branch,
    Remote,
    Tag,
    /// An id, or any other spec that names a commit rather than a ref.
    Commit,
}

/// The commit a revision spec names, and what named it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub id: String,
    /// The ref's short name, or the spec as given for a commit.
    pub name: String,
    pub kind: RevisionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    /// A commit, by full or abbreviated id.
    Commit(String),
    /// The files on disk, tracked or untracked but not ignored.
    Working,
}

/// A side, at a path inside it: a folder for a listing, a file for its bytes,
/// and empty for the whole tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideAt {
    pub side: Side,
    pub path: String,
}

/// What `head` has that `base` lacks, newest first, and how the two stand.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRange {
    pub commits: Vec<Commit>,
    /// Set when `commits` stops at [`COMPARE_COMMITS`], or lists none as
    /// counting them read more than the budget allows.
    pub truncated: bool,
    /// Commits `head` has that `base` lacks, one past [`MAX_DIVERGENCE`] at
    /// most. `None` when counting them reads more than the budget allows.
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
}

/// Two sides to compare: `base` and `head` are revision specs, each absent for the working tree,
/// and `base_path` and `head_path` pick a folder on each side, the whole tree when empty.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareRequest {
    pub base: Option<String>,
    pub head: Option<String>,
    #[serde(default)]
    pub base_path: String,
    #[serde(default)]
    pub head_path: String,
    /// Diffs `base` against `head` itself rather than against where the two met.
    #[serde(default)]
    pub direct: bool,
    /// Lists only the files, leaving out the commits and how far apart the sides are, which take
    /// a walk of the history.
    #[serde(default)]
    pub files_only: bool,
}

/// What `head` changed against `base`, as [`Repo::compare`] reads it.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compared {
    pub base: Option<Resolved>,
    pub head: Option<Resolved>,
    pub merge_base: Option<String>,
    /// Set when the files read against where the two met, and they never did: `files` is then
    /// empty, and only a direct compare reads them.
    pub no_merge_base: bool,
    pub range: CommitRange,
    /// The commit `files` are read against, `None` for the working tree.
    pub old_id: Option<String>,
    pub files: CommitFiles,
}

struct SnapshotLimits {
    files: usize,
    bytes: u64,
}

impl Repo {
    /// What `request`'s `head` changed against its `base`. Two whole revisions read `head`
    /// against where it left `base`, unless `direct`, and list the commits `head` has that `base`
    /// lacks, unless `files_only`. The working tree as `head` reads against where `HEAD` left
    /// `base`, which is what committing it would bring. Folders always compare as they are.
    pub(in crate::scm) fn compare(&self, request: &CompareRequest) -> Result<Compared, ScmError> {
        let resolve = |spec: &Option<String>| {
            spec.as_deref()
                .map(|spec| self.resolve_revision(spec))
                .transpose()
        };
        let (base, head) = (resolve(&request.base)?, resolve(&request.head)?);
        let whole = request.base_path.is_empty() && request.head_path.is_empty();
        let met = whole && !request.direct;
        let range = match (&base, &head) {
            (Some(base), Some(head)) if whole && !request.files_only => {
                self.compare_commits(&base.id, &head.id)?
            }
            _ => CommitRange::default(),
        };
        let merge_base = match (&base, &head) {
            (Some(base), Some(head)) if whole => self.merge_base(&base.id, &head.id)?,
            (Some(base), None) if whole => match self.head_commit()? {
                Some(current) => self.merge_base(&base.id, &current.id)?,
                None => None,
            },
            _ => None,
        };
        let no_merge_base = met && base.is_some() && merge_base.is_none();
        let old_id = base.as_ref().map(|base| {
            merge_base
                .clone()
                .filter(|_| met)
                .unwrap_or_else(|| base.id.clone())
        });
        let files = match no_merge_base {
            true => CommitFiles::default(),
            false => self.compare_files(
                &SideAt {
                    side: old_id.clone().map_or(Side::Working, Side::Commit),
                    path: request.base_path.clone(),
                },
                &SideAt {
                    side: head
                        .as_ref()
                        .map_or(Side::Working, |head| Side::Commit(head.id.clone())),
                    path: request.head_path.clone(),
                },
            )?,
        };
        Ok(Compared {
            base,
            head,
            merge_base,
            no_merge_base,
            range,
            old_id,
            files,
        })
    }

    /// The commit `spec` names: a ref by short or full name, peeled through
    /// tags, or anything else git reads as a commit. A full id is read as an
    /// id even where a ref has the same name, as git does.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(in crate::scm) fn resolve_revision(&self, spec: &str) -> Result<Resolved, ScmError> {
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
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(in crate::scm) fn merge_base(
        &self,
        one: &str,
        two: &str,
    ) -> Result<Option<String>, ScmError> {
        let repo = self.open()?;
        let (one, two) = (commit_id(&repo, one)?, commit_id(&repo, two)?);
        Ok(repo
            .merge_base(one, two)
            .map_err(read_error)?
            .map(|id| id.to_string()))
    }

    /// Every path that differs from `old` to `new`, read at their paths, by
    /// full path: `relative` on the new side, and `from` where the old side's
    /// path is another, as across two folders or a rename. Across two
    /// folders, an added file's `from` is where it would be on the old side,
    /// which holds nothing there.
    pub(in crate::scm) fn compare_files(
        &self,
        old: &SideAt,
        new: &SideAt,
    ) -> Result<CommitFiles, ScmError> {
        let repo = self.compare_repository()?;
        let old_tree = self.tree_of(&repo, old)?;
        let new_tree =
            match new.side == old.side && (new.side != Side::Working || new.path == old.path) {
                true => old_tree,
                false => self.tree_of(&repo, new)?,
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
            file.from = (before != file.relative).then_some(before);
        }
        Ok(listed)
    }

    /// The commits `head` has and `base` lacks, newest first, and how far
    /// apart the two are. Listing them paints the history newest first
    /// until every queued commit is reached from both, as counting how far
    /// apart they are does, so they are listed only once that count stayed
    /// within [`COMPARE_BUDGET`]; past it, none are, and the list is marked
    /// truncated.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(in crate::scm) fn compare_commits(
        &self,
        base: &str,
        head: &str,
    ) -> Result<CommitRange, ScmError> {
        let repo = self.open()?;
        let (base, head) = (commit_id(&repo, base)?, commit_id(&repo, head)?);
        let commit_graph = repo.commit_graph_if_enabled().map_err(read_error)?;
        let Some(apart) = Comparison::new(
            lineage_of(&repo, self.common_dir()?)?,
            repo.revision_graph(commit_graph.as_ref()),
            COMPARE_BUDGET,
        )
        .of(head, base)?
        else {
            return Ok(CommitRange {
                truncated: true,
                ..CommitRange::default()
            });
        };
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
        Ok(CommitRange {
            commits,
            truncated,
            ahead: Some(apart.left.min(MAX_DIVERGENCE + 1)),
            behind: Some(apart.right.min(MAX_DIVERGENCE + 1)),
        })
    }

    /// One file's bytes on each side, `None` for a side without it. The
    /// working side is read from disk, never from inside another repository.
    pub(in crate::scm) fn compare_bytes(
        &self,
        old: &SideAt,
        new: &SideAt,
    ) -> Result<BlobSides, ScmError> {
        let repo = self.open()?;
        Ok((self.bytes_at(&repo, old)?, self.bytes_at(&repo, new)?))
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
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

    pub(super) fn working_bytes(&self, relative: &str) -> Result<Option<Vec<u8>>, ScmError> {
        let root = Root::new(&self.workdir).map_err(read_error)?;
        let too_large = |error| confined_error(error, ScmError::TooLarge);
        if in_repository(&root, relative).map_err(too_large)? {
            return Err(ScmError::NestedRepository(relative.to_owned()));
        }
        Ok(on_disk(&root, relative)
            .map_err(too_large)?
            .map(|(_, bytes)| bytes))
    }

    /// The repository a comparison reads: every object it writes kept in
    /// memory, and no program its config names left to run, as `git status`
    /// would run a filter's.
    fn compare_repository(&self) -> Result<Repository, ScmError> {
        let mut repo = self.open()?.with_object_memory();
        without_external_programs(&mut repo)?;
        Ok(repo)
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    fn tree_of(&self, repo: &Repository, at: &SideAt) -> Result<ObjectId, ScmError> {
        match &at.side {
            Side::Commit(id) => Ok(repo
                .find_commit(commit_id(repo, id)?)
                .map_err(read_error)?
                .tree_id()
                .map_err(read_error)?
                .detach()),
            Side::Working => self.working_tree(repo, &SNAPSHOT_LIMITS, &at.path),
        }
    }

    /// The working tree as a tree in the object memory of `repo`, a
    /// [`Self::compare_repository`]: `HEAD`'s tree with every path
    /// `git status` reports inside `folder` read from disk, each untracked
    /// file included. Bytes pass the filters git applies on adding them,
    /// but no filter driver, which `repo` names none of; where the filesystem keeps no
    /// executable bit or symlink, the index's mode stands. A nested
    /// repository, and whatever lies inside one, keeps what `HEAD` has.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    fn working_tree(
        &self,
        repo: &Repository,
        limits: &SnapshotLimits,
        folder: &str,
    ) -> Result<ObjectId, ScmError> {
        let walk = repo.dirwalk_options().map_err(read_error)?;
        let platform = repo
            .status(Discard)
            .map_err(read_error)?
            .index_worktree_options_mut(|options| options.dirwalk_options = Some(walk))
            .untracked_files(UntrackedFiles::Files)
            .index_worktree_rewrites(None)
            .index_worktree_submodules(None)
            .tree_index_track_renames(TrackRenames::Disabled);
        let inside = (!folder.is_empty()).then(|| BString::from(format!("{TOP_LITERAL}{folder}")));
        let mut changed = BTreeSet::new();
        for item in platform.into_iter(inside).map_err(read_error)? {
            let item = item.map_err(read_error)?;
            if matches!(&item, StatusItem::IndexWorktree(change) if is_repository(change)) {
                continue;
            }
            changed.insert(item.location().to_str_lossy().into_owned());
            if changed.len() > limits.files {
                return Err(ScmError::TooLargeToCompare);
            }
        }
        let root = Root::new(&self.workdir).map_err(read_error)?;
        let too_large = |error| confined_error(error, ScmError::TooLargeToCompare);
        let (mut filters, index) = repo.filter_pipeline(None).map_err(read_error)?;
        let capabilities = repo.filesystem_options().map_err(read_error)?;
        let base = repo.head_tree_id_or_empty().map_err(read_error)?.detach();
        let mut editor = repo.edit_tree(base).map_err(read_error)?;
        let mut found = Vec::new();
        let mut bytes = 0;
        for path in &changed {
            if in_repository(&root, path).map_err(too_large)? {
                continue;
            }
            let Some((kind, content)) = on_disk(&root, path).map_err(too_large)? else {
                editor.remove(path).map_err(read_error)?;
                continue;
            };
            bytes += content.len() as u64;
            if bytes > limits.bytes {
                return Err(ScmError::TooLargeToCompare);
            }
            let indexed = index.entry_by_path(BStr::new(path)).map(|entry| entry.mode);
            let kind = recorded_kind(kind, indexed, &capabilities);
            let content = match kind {
                EntryKind::Link => content,
                _ => {
                    let mut converted = Vec::new();
                    filters
                        .convert_to_git(content.as_slice(), Path::new(path), &index)
                        .map_err(read_error)?
                        .read_to_end(&mut converted)
                        .map_err(read_error)?;
                    converted
                }
            };
            found.push((path, kind, repo.write_blob(&content).map_err(read_error)?));
        }
        for (path, kind, id) in found {
            editor.upsert(path, kind, id).map_err(read_error)?;
        }
        Ok(editor.write().map_err(read_error)?.detach())
    }
}

/// Whether `spec` may name a revision to compare: no option, whitespace or
/// control character, no `:`, and no search of commit messages.
pub fn valid_revision_spec(spec: &str) -> bool {
    (1..=MAX_REVISION_SPEC).contains(&spec.len())
        && !spec.starts_with(OPTION_PREFIX)
        && !spec.contains(MESSAGE_SEARCH)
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
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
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
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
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

/// What is on disk at `relative`, a link read as its target. `None` where
/// nothing is there that a tree holds a blob for: no file, a folder, or a
/// special file.
fn on_disk(root: &Root, relative: &str) -> Result<Option<(EntryKind, Vec<u8>)>, confined::Error> {
    let Some(path) = located(root, relative)? else {
        return Ok(None);
    };
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if absent(&error) => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(metadata) => metadata,
    };
    let kind = match file_mode(&metadata) {
        Mode::SYMLINK => EntryKind::Link,
        _ if !metadata.is_file() => return Ok(None),
        Mode::FILE_EXECUTABLE => EntryKind::BlobExecutable,
        _ => EntryKind::Blob,
    };
    let bytes = match kind {
        EntryKind::Link => root.read_link(relative),
        _ => root.read(relative),
    };
    match bytes {
        Ok(bytes) => Ok(Some((kind, bytes))),
        Err(confined::Error::Io(error)) if absent(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether `error` says nothing is at a path, a file standing where a
/// folder of it would be included.
fn absent(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Where `relative` is on disk, its folders resolved, `None` where one of
/// them is missing, a file, or a link to nothing.
fn located(root: &Root, relative: &str) -> Result<Option<PathBuf>, confined::Error> {
    match root.entry_path(relative) {
        Err(confined::Error::Io(error)) if absent(&error) => Ok(None),
        Err(confined::Error::Dangling) => Ok(None),
        located => located.map(Some),
    }
}

/// Whether `relative`, its folders resolved, is or lies inside another
/// repository below the worktree.
fn in_repository(root: &Root, relative: &str) -> Result<bool, confined::Error> {
    let Some(resolved) = located(root, relative)? else {
        return Ok(false);
    };
    Ok(resolved
        .ancestors()
        .take_while(|folder| *folder != root.path())
        .any(|folder| folder.is_dir() && fs::symlink_metadata(folder.join(GIT_DIR)).is_ok()))
}

/// The kind git records for a file on disk of `kind` that the index holds
/// with mode `indexed`: the index's executable bit, or its symlink, where
/// the filesystem keeps none, and no executable bit for a new file then.
fn recorded_kind(kind: EntryKind, indexed: Option<Mode>, capabilities: &Capabilities) -> EntryKind {
    if kind == EntryKind::Link {
        return kind;
    }
    match indexed {
        Some(Mode::SYMLINK) if !capabilities.symlink => EntryKind::Link,
        Some(Mode::FILE_EXECUTABLE) if !capabilities.executable_bit => EntryKind::BlobExecutable,
        _ if !capabilities.executable_bit => EntryKind::Blob,
        _ => kind,
    }
}

fn confined_error(error: confined::Error, too_large: ScmError) -> ScmError {
    match error {
        confined::Error::TooLarge => too_large,
        error => read_error(error),
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "tests build and read the repositories they check in process"
)]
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
    const FULL_MAIN: &str = "refs/heads/main";
    const FULL_ORIGIN_MAIN: &str = "refs/remotes/origin/main";
    const FULL_TAG: &str = "refs/tags/v1";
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
    #[cfg(unix)]
    const EXECUTABLE: u32 = 0o755;
    const ID_PREFIX: usize = 7;
    const WRONG_COMMIT: &str = "the spec resolved to another commit";
    const WRONG_FILES: &str = "the comparison lists other files than the sides differ by";
    const WRONG_REFUSAL: &str = "the comparison was not refused the way it should be";
    const WRONG_SIDES: &str = "a listed file reads other bytes than each side holds";
    const MODE_LOST: &str = "the working tree snapshot recorded another mode than git would";
    const SWAP: &str = "swap";
    const SWAP_INNER: &str = "swap/inner.txt";
    const VENDORED: &str = "vendored";
    const VENDORED_FILE: &str = "vendored/file.txt";
    #[cfg(unix)]
    const ALIAS: &str = "alias";
    #[cfg(unix)]
    const ALIAS_FILE: &str = "alias/inside.txt";
    const ATTRIBUTES: &str = ".gitattributes";
    const CRLF_FILTERED: &str = "*.txt text eol=crlf filter=marker\n";
    const FILTER_CLEAN: &str = "filter.marker.clean";
    const FILTER_RAN: &str = "filter-ran";
    const FILTER_PROGRAM: &str = "touch filter-ran";
    const SHOW_UNTRACKED: &str = "status.showUntrackedFiles";
    #[cfg(unix)]
    const FILE_MODE: &str = "core.fileMode";
    #[cfg(unix)]
    const SYMLINKS: &str = "core.symlinks";
    const NO: &str = "no";
    #[cfg(unix)]
    const FALSE: &str = "false";
    const LF: &str = "\n";
    const CRLF: &str = "\r\n";
    const PROGRAM_RAN: &str = "a filter program the config names ran";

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
    #[test_case("main^{/fix}", false ; "message_search_from_a_revision")]
    #[test_case("main^{commit}", true ; "peeled_to_a_commit")]
    fn a_revision_spec_is_checked_before_git_reads_it(spec: &str, valid: bool) {
        assert_eq!(valid_revision_spec(spec), valid);
    }

    #[test_case(Named::Spec(HEAD), HEAD, RevisionKind::Head, Commit::Second ; "head")]
    #[test_case(Named::Spec(MAIN), MAIN, RevisionKind::Branch, Commit::Second ; "branch")]
    #[test_case(Named::Spec(ORIGIN_MAIN), ORIGIN_MAIN, RevisionKind::Remote, Commit::Second ; "remote_branch")]
    #[test_case(Named::Spec(TAG), TAG, RevisionKind::Tag, Commit::First ; "annotated_tag_peeled")]
    #[test_case(Named::Spec(FULL_MAIN), MAIN, RevisionKind::Branch, Commit::Second ; "full_branch_name")]
    #[test_case(Named::Spec(FULL_ORIGIN_MAIN), ORIGIN_MAIN, RevisionKind::Remote, Commit::Second ; "full_remote_branch_name")]
    #[test_case(Named::Spec(FULL_TAG), TAG, RevisionKind::Tag, Commit::First ; "full_tag_name")]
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
        assert_eq!(repo.merge_base(MAIN, FEATURE).unwrap(), Some(first));
    }

    #[test_case((); "orphan")]
    fn unrelated_histories_have_no_merge_base(_: ()) {
        let (tmp, repo, _) = history();
        git(tmp.path(), &["switch", "-q", "--orphan", ORPHAN]);
        commit(tmp.path(), ORPHAN);

        let range = repo.compare_commits(MAIN, ORPHAN).unwrap();

        assert_eq!(repo.merge_base(MAIN, ORPHAN).unwrap(), None);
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
            &at(Side::Commit(id.clone()), RIGHT),
        );

        assert_eq!(
            files,
            [
                (
                    format!("{RIGHT}/{ONLY_LEFT}"),
                    Some(format!("{LEFT}/{ONLY_LEFT}")),
                    GitMark::Deleted
                ),
                (
                    format!("{RIGHT}/{ONLY_RIGHT}"),
                    Some(format!("{LEFT}/{ONLY_RIGHT}")),
                    GitMark::Added
                ),
                (
                    format!("{RIGHT}/{SHARED}"),
                    Some(format!("{LEFT}/{SHARED}")),
                    GitMark::Modified
                ),
            ],
            "{WRONG_FILES}"
        );
        let sides = files
            .into_iter()
            .map(|(relative, from, _)| {
                repo.compare_bytes(
                    &at(Side::Commit(id.clone()), &from.unwrap()),
                    &at(Side::Commit(id.clone()), &relative),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sides,
            [
                (Some(TEXT.as_bytes().to_vec()), None),
                (None, Some(OTHER_TEXT.as_bytes().to_vec())),
                (
                    Some(TEXT.as_bytes().to_vec()),
                    Some(EDITED.as_bytes().to_vec())
                ),
            ],
            "{WRONG_SIDES}"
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
            expected.insert(2, (owned(LINK), None, GitMark::Added));
        }
        assert_eq!(files, expected, "{WRONG_FILES}");
    }

    #[cfg(unix)]
    #[test_case((); "link_and_executable")]
    fn the_working_snapshot_keeps_links_and_the_executable_bit(_: ()) {
        let (_tmp, repo, _) = working();
        let memory = repo.compare_repository().unwrap();

        let id = repo
            .working_tree(&memory, &super::SNAPSHOT_LIMITS, "")
            .unwrap();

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
        let memory = repo.compare_repository().unwrap();

        let refused = repo.working_tree(&memory, &SnapshotLimits { files, bytes }, "");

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

    #[derive(Clone, Copy, Debug)]
    enum Setting {
        UntrackedHidden,
        ConvertedEndings,
        #[cfg(unix)]
        NoFileMode,
        #[cfg(unix)]
        NoSymlinks,
    }

    #[test_case(SWAP_INNER, SWAP, &[(SWAP, GitMark::Added), (SWAP_INNER, GitMark::Deleted)] ; "folder_to_file")]
    #[test_case(SWAP, SWAP_INNER, &[(SWAP, GitMark::Deleted), (SWAP_INNER, GitMark::Added)] ; "file_to_folder")]
    fn a_path_turned_between_file_and_folder_compares_both_sides(
        committed: &str,
        written: &str,
        expected: &[(&str, GitMark)],
    ) {
        let (tmp, repo, _) = history();
        let dir = tmp.path();
        write(dir, committed, TEXT);
        let head = commit(dir, "swap base");
        match dir.join(SWAP).is_dir() {
            true => fs::remove_dir_all(dir.join(SWAP)).unwrap(),
            false => fs::remove_file(dir.join(SWAP)).unwrap(),
        }
        write(dir, written, OTHER_TEXT);

        let files = listed(
            &repo,
            &at(Side::Commit(head.clone()), ""),
            &at(Side::Working, ""),
        );

        let expected: Vec<_> = expected
            .iter()
            .map(|&(path, mark)| (owned(path), None, mark))
            .collect();
        assert_eq!(files, expected, "{WRONG_FILES}");
        let side = |path: &str| {
            repo.compare_bytes(
                &at(Side::Commit(head.clone()), path),
                &at(Side::Working, path),
            )
            .unwrap()
        };
        assert_eq!(
            (side(committed), side(written)),
            (
                (Some(TEXT.as_bytes().to_vec()), None),
                (None, Some(OTHER_TEXT.as_bytes().to_vec()))
            ),
            "{WRONG_SIDES}"
        );
    }

    #[test_case(Setting::UntrackedHidden, &[(UNTRACKED, GitMark::Added)], (UNTRACKED, EntryKind::Blob) ; "untracked_files_hidden_from_status")]
    #[test_case(Setting::ConvertedEndings, &[], (KEPT, EntryKind::Blob) ; "line_endings_a_filter_converts")]
    #[cfg_attr(unix, test_case(Setting::NoFileMode, &[(SCRIPT, GitMark::Modified)], (SCRIPT, EntryKind::Blob) ; "no_executable_bit"))]
    #[cfg_attr(unix, test_case(Setting::NoSymlinks, &[(LINK, GitMark::Modified)], (LINK, EntryKind::Link) ; "no_symlinks"))]
    fn the_working_tree_reads_as_git_would_add_it(
        setting: Setting,
        changed: &[(&str, GitMark)],
        (path, recorded): (&str, EntryKind),
    ) {
        let (tmp, repo, _) = history();
        let dir = tmp.path();
        let config = |key: &str, value: &str| git(dir, &["config", key, value]);
        match setting {
            Setting::UntrackedHidden => {
                config(SHOW_UNTRACKED, NO);
                write(dir, UNTRACKED, OTHER_TEXT);
            }
            Setting::ConvertedEndings => {
                write(dir, ATTRIBUTES, CRLF_FILTERED);
                commit(dir, ATTRIBUTES);
                config(FILTER_CLEAN, FILTER_PROGRAM);
                write(dir, KEPT, &EDITED.replace(LF, CRLF));
            }
            #[cfg(unix)]
            Setting::NoFileMode => {
                write(dir, SCRIPT, TEXT);
                commit(dir, SCRIPT);
                config(FILE_MODE, FALSE);
                write(dir, SCRIPT, EDITED);
                fs::set_permissions(dir.join(SCRIPT), fs::Permissions::from_mode(EXECUTABLE))
                    .unwrap();
            }
            #[cfg(unix)]
            Setting::NoSymlinks => {
                symlink(KEPT, dir.join(LINK)).unwrap();
                commit(dir, LINK);
                config(SYMLINKS, FALSE);
                fs::remove_file(dir.join(LINK)).unwrap();
                write(dir, LINK, GONE);
            }
        }
        let memory = repo.compare_repository().unwrap();

        let files = listed(
            &repo,
            &at(Side::Commit(owned(HEAD)), ""),
            &at(Side::Working, ""),
        );
        let snapshot = repo
            .working_tree(&memory, &super::SNAPSHOT_LIMITS, "")
            .unwrap();

        let expected: Vec<_> = changed
            .iter()
            .map(|&(path, mark)| (owned(path), None, mark))
            .collect();
        assert_eq!(files, expected, "{WRONG_FILES}");
        let kind = memory
            .find_tree(snapshot)
            .unwrap()
            .peel_to_entry_by_path(Path::new(path))
            .unwrap()
            .map(|entry| entry.mode().kind());
        assert_eq!(kind, Some(recorded), "{MODE_LOST}");
        assert!(!dir.join(FILTER_RAN).exists(), "{PROGRAM_RAN}");
    }

    #[test_case((); "tracked_files_of_a_folder_made_a_repository")]
    fn the_snapshot_keeps_head_inside_a_nested_repository(_: ()) {
        let (tmp, repo, _) = history();
        let dir = tmp.path();
        write(dir, VENDORED_FILE, TEXT);
        let head = commit(dir, VENDORED);
        git(dir, &["init", "-q", VENDORED]);
        write(dir, VENDORED_FILE, EDITED);

        let files = listed(&repo, &at(Side::Commit(head), ""), &at(Side::Working, ""));

        assert_eq!(files, [], "{WRONG_FILES}");
    }

    #[cfg(unix)]
    #[test_case((); "through_a_linked_folder")]
    fn a_working_file_reached_through_a_link_into_a_nested_repository_is_refused(_: ()) {
        let (tmp, repo, _) = working();
        symlink(NESTED, tmp.path().join(ALIAS)).unwrap();

        let refused = repo.compare_bytes(&at(Side::Working, KEPT), &at(Side::Working, ALIAS_FILE));

        assert!(
            matches!(refused, Err(ScmError::NestedRepository(_))),
            "{WRONG_REFUSAL}: {refused:?}"
        );
    }

    #[test_case((); "one_change_inside_many_outside")]
    fn a_folder_snapshot_reads_only_the_folder(_: ()) {
        let (tmp, repo, _) = history();
        let dir = tmp.path();
        write(dir, &format!("{LEFT}/{SHARED}"), TEXT);
        let head = commit(dir, LEFT);
        write(dir, &format!("{LEFT}/{SHARED}"), EDITED);
        write(dir, KEPT, OTHER_TEXT);
        write(dir, UNTRACKED, OTHER_TEXT);
        let memory = repo.compare_repository().unwrap();
        let one_file = SnapshotLimits {
            files: 1,
            bytes: MAX_SNAPSHOT_BYTES,
        };

        let snapshot = repo.working_tree(&memory, &one_file, LEFT);
        let files = listed(
            &repo,
            &at(Side::Commit(head), LEFT),
            &at(Side::Working, LEFT),
        );

        assert!(snapshot.is_ok(), "{WRONG_REFUSAL}: {snapshot:?}");
        assert_eq!(
            files,
            [(format!("{LEFT}/{SHARED}"), None, GitMark::Modified)],
            "{WRONG_FILES}"
        );
    }
}
