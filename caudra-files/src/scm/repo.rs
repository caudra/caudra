//! The repository, through `gix`.
//!
//! Reads are a status walk; writes are index surgery. Staging hashes the
//! worktree file into the object database and points the index entry at it,
//! unstaging points it back at `HEAD`, and both drop the cached tree extension
//! so the next reader rebuilds it rather than trusting a stale one.

#[cfg(test)]
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};
use std::error::Error;
use std::fmt::Display;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufWriter, Write};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_engine::{MEBIBYTE, process};
use gix::Error as GixError;
use gix::ObjectId;
use gix::Reference;
use gix::Repository;
use gix::attrs::StateRef;
use gix::bstr::{BStr, ByteSlice};
use gix::config::File as ConfigFile;
use gix::config::tree::Status;
use gix::diff::Rewrites;
use gix::diff::blob::Platform as DiffCache;
use gix::dir::entry::Kind as DiskKind;
use gix::fs::SharedPermissions;
use gix::hash::Kind as HashKind;
use gix::index::entry::{Flags, Mode, Stage, Stat};
use gix::lock::File as LockFile;
use gix::lock::acquire::Fail;
use gix::object::Kind;
use gix::object::tree::EntryKind;
use gix::object::tree::diff::{Action, Change as TreeChange, ChangeDetached};
use gix::odb::find::Header;
use gix::prelude::TreeDiffChangeExt;
use gix::refs::{FullName, FullNameRef, TargetRef};
use gix::remote::Direction;
use gix::revision::walk::Sorting;
use gix::revwalk::Graph;
use gix::revwalk::graph::Commit as GraphNode;
use gix::state::InProgress;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item as WorktreeItem;
use gix::status::tree_index::TrackRenames;
use gix::traverse::commit::ParentIds;
use gix::traverse::commit::simple::CommitTimeOrder;
use gix::url::Scheme;
use gix::worktree::stack::state::attributes::Source as AttributeSource;
use serde::{Deserialize, Serialize};
use tempfile::Builder;
use tracing::{debug, warn};
use workcell_git::{MAX_DELTA_CHAIN, MAX_OBJECT_ALLOCATION_BYTES};

use crate::fs::confined::{self, MAX_FILE_BYTES, MAX_GRAPH_BYTES, Root};
use crate::fs::read::SaveError;
use crate::fs::swap::{Replacement, Swap};
use crate::fs::tree::GitMark;
use crate::scm::engine::{Checked, Engine, Entry, EntryAt, MAX_RESTORED_BYTES};
use crate::scm::graph::{self, GraphCommit, GraphContext, GraphLayout, GraphRow};
use crate::scm::remote::{NamedWebRemote, WebRemote};
use conflict::index_kind;

mod compare;
mod conflict;
mod file_log;
mod hunk;
mod mention;
mod merge;
mod revision;
mod templates;

pub use compare::{
    COMPARE_COMMITS, CommitRange, CompareRequest, Compared, INVALID_REVISION, NOT_A_FOLDER,
    Resolved, RevisionKind, Side, SideAt, TOO_LARGE_TO_COMPARE, valid_revision_spec,
};
pub use conflict::{
    Choice, ConflictKind, ConflictLabels, ConflictSides, ConflictStages, Expected, Resolution,
    ResolveError, STALE_CONFLICT, WorkingResult,
};
pub(in crate::scm) use file_log::file_log_in;
pub use file_log::{FileLog, FileRevision};
pub use hunk::{
    HUNK_OUTSIDE, HunkAction, HunkEdit, HunkError, LineRange, NO_HUNK_SIDE, STALE_HUNK,
};
pub use mention::{COMMIT_FILES, ChangeKind, CommitDetail, CommitFile, CommitSummary};
pub(in crate::scm) use mention::{detail_of, log_of};
pub use merge::{MERGE_CONFLICT_FILES, MergeConflict, MergeConflictKind, Mergeability};
pub(in crate::scm) use revision::RevisionReader;
pub use templates::{MAX_TEMPLATE_BYTES, Template, TemplatePaths};

pub const NOT_UTF8_SOURCE: &str = "is not a UTF-8 path, so a permission check cannot name it";
pub const SEPARATE_REPOSITORY: &str =
    "is a separate git repository. Open it on its own to see or commit its changes";
pub const UNMERGED: &str = "has a merge conflict. Resolve it before discarding it";
pub const FOLDER_IN_HEAD: &str = "is a folder in HEAD. Unstage the files inside it instead";
pub const CHANGED_WHILE_WRITING: &str =
    "changed while this change was being written, so nothing was written. Refresh and try again";
/// What a discard's folder of blobs read from git is named after, in the git directory.
const DISCARD_PREFIX: &str = "caudra-discard-";
const LOG_LIMIT: usize = 200;
const GRAPH_EXTENSION: &str = "cgraph";
pub(crate) const ID_LENGTH: usize = 7;
/// How many commits one history walk reads before it stops. The view pages
/// through what the walk found, so this bounds the work behind every page.
pub const HISTORY_WALK_LIMIT: usize = 10_000;
/// The most commits one history page returns, whatever the caller asked for.
pub const HISTORY_PAGE_LIMIT: usize = 500;
/// The most bytes of JSON one graph page's commits and rows take, so a page of long messages or
/// many lanes still fits the git engine's answer. The next page goes on where it stopped.
pub(in crate::scm) const MAX_GRAPH_PAGE_BYTES: usize = 12 * MIB;
/// The most bytes of a commit's subject, author or email a history page carries.
pub(in crate::scm) const MAX_PAGE_LINE_BYTES: usize = 4 * 1024;
/// The most bytes of a commit's body a history page carries.
const MAX_PAGE_BODY_BYTES: usize = 64 * 1024;
/// What ends a subject, author or email a history page cut short.
pub const LINE_CUT: &str = "…";
/// What ends a body a history page cut short.
pub const BODY_CUT: &str = "\n\n(The rest of this message is too long to show here.)";
/// What a detached `HEAD` is called among the refs of its commit.
const DETACHED_HEAD: &str = "HEAD";
const HEAD: &str = "HEAD";
/// How many paths of one commit are listed and line-counted. A merge or a
/// formatting sweep can touch tens of thousands, and counting their lines is
/// the slow part of reading a commit.
const COMMIT_DIFF_FILES: usize = 1_000;
const MERGE_HEAD: &str = "MERGE_HEAD";
/// The file every `git fetch` rewrites, in the fetching worktree's git dir.
const FETCH_HEAD: &str = "FETCH_HEAD";
const STASH_REF: &str = "refs/stash";
/// How `git stash` opens the reflog message of a stash it named itself, and of
/// one given a message.
const STASH_PREFIXES: [&str; 2] = ["WIP on ", "On "];
const STASH_BRANCH_END: &str = ": ";
/// What a stash made on a detached `HEAD` names as its branch.
const STASH_NO_BRANCH: &str = "(no branch)";
const BRANCH_PREFIX: &str = "refs/heads/";
const REMOTE_PREFIX: &str = "refs/remotes/";
const TAG_PREFIX: &str = "refs/tags/";
/// What a refspec side matches any part of a name with.
const WILDCARD: char = '*';
/// The symbolic ref naming a remote's default branch, under the remote.
const REMOTE_HEAD: &str = "HEAD";
const DEFAULT_BRANCH_KEY: &str = "init.defaultBranch";
/// The default branch, in turn, when neither the remote nor the config names one.
const DEFAULT_BRANCH_NAMES: [&str; 2] = ["main", "master"];
/// The largest count of commits one branch has and another lacks that
/// [`Repo::branch_states`] reports; a larger one reads as one past it.
pub const MAX_DIVERGENCE: usize = 1_000;
/// How many commits one comparison of two branches reads before it gives up,
/// so an unrelated or long-diverged branch costs a bounded walk.
const COMPARE_BUDGET: usize = 20_000;
/// How many compared pairs of commits stay remembered across calls.
pub(super) const MAX_REMEMBERED_COMPARISONS: usize = 4_096;
/// The folder of the common git directory that holds each linked worktree's.
const LINKED_WORKTREES: &str = "worktrees";
/// The commits [`Repo::branch_states`] keeps decoded while it walks from one
/// branch to the next, which mostly share history.
const STATES_OBJECT_CACHE: usize = 16 * 1024 * 1024;
const OPTION_PREFIX: char = '-';
/// How long an index write waits, backing off, for another git process to
/// release `index.lock`. `git status` takes it briefly to refresh stat data.
const INDEX_LOCK_WAIT: Duration = Duration::from_secs(1);
#[cfg(test)]
pub(super) const INDEX_WRITE_FAILED: &str = "the index could not be written";
/// The attribute `binary` unsets, and `-diff` unsets on its own.
const DIFF_ATTRIBUTE: &str = "diff";
/// The longest revision a caller may name a commit by.
const MAX_REVISION_BYTES: usize = 256;
/// How many annotated tags a revision may point through to its commit.
const MAX_TAG_LINKS: usize = 4;
const MIB: usize = 1024 * 1024;

#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize)]
pub enum ScmError {
    #[error("{0} is not inside a git repository")]
    NotARepository(PathBuf),
    #[error("cannot read the repository: {0}")]
    Read(String),
    #[error("cannot update the index: {0}")]
    Write(String),
    #[error("Git file exceeds the 8 MiB limit")]
    TooLarge,
    #[error(
        "Reading this Git object needs more than {} MiB of memory",
        MAX_OBJECT_ALLOCATION_BYTES / MIB
    )]
    ObjectTooLarge,
    #[error(
        "Git stores this object as a chain of more than {MAX_DELTA_CHAIN} deltas, which takes too long to read"
    )]
    DeltaChainTooLong,
    #[error("no branch, remote branch or tag is named {0}")]
    UnknownRef(String),
    #[error("no commit is named {0}")]
    UnknownCommit(String),
    #[error("{0} {SEPARATE_REPOSITORY}")]
    NestedRepository(String),
    #[error("{0} {FOLDER_IN_HEAD}")]
    FolderInHead(String),
    #[error("{0} {UNMERGED}")]
    Unmerged(String),
    #[error("{0} {CHANGED_WHILE_WRITING}")]
    Changed(String),
    #[error("{0} {INVALID_REVISION}")]
    InvalidRevision(String),
    #[error("nothing is at {0} on that side")]
    NoSuchPath(String),
    #[error("{0} {NOT_A_FOLDER}")]
    NotAFolder(String),
    #[error("{TOO_LARGE_TO_COMPARE}")]
    TooLargeToCompare,
    #[error("{0} {NOT_UTF8_SOURCE}")]
    NotUtf8(String),
    #[error("This file's sides differ in too many places to merge line by line")]
    TooManyMergeRegions,
    #[error("Reading the repository took longer than the {0}-second limit")]
    TimeLimit(u64),
    #[error("Reading the repository needed more than {0} MiB of memory")]
    MemoryLimit(u64),
    #[error("Git reads stayed busy with other requests. Try again shortly")]
    Busy,
    #[error(
        "the Caudra binary on disk is missing or a different version from the one running. Restart Caudra to read the repository"
    )]
    Restart,
    #[error("reading the repository was cancelled")]
    Cancelled,
}

/// An operation git stopped partway through, which it either finishes or
/// aborts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Merge,
    CherryPick,
    Revert,
    Rebase,
}

impl Operation {
    /// The git subcommand that runs it, and aborts it with `--abort`.
    pub const fn command(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Rebase => "rebase",
        }
    }
}

/// One path the repository has something to say about. A path modified both in
/// the index and in the worktree produces two of these, which is what lets the
/// view list it under both headings the way `git status` describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub relative: String,
    /// Where a rename moved the file from, which is the path its old side is
    /// read at.
    pub from: Option<String>,
    pub path: PathBuf,
    pub staged: bool,
    pub mark: GitMark,
    /// Another repository inside this one, a nested clone or a submodule. Git
    /// lists it as one entry and never what is inside it.
    pub repository: bool,
}

/// The message is kept whole. A workspace session only ever learns a body from
/// the log page it already asked for, so a body dropped here is one no later
/// read can recover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub id: String,
    pub summary: String,
    /// The message past its subject. `None` is a commit whose message is a
    /// subject and nothing else.
    pub body: Option<String>,
    pub author: String,
    pub email: String,
    /// Seconds since the Unix epoch.
    pub committed: i64,
    pub parents: Vec<String>,
}

/// Every path one commit touched, which is what the graph lists under it. The
/// two sides of any one of them are read later, and only for the path a reader
/// actually opened.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFiles {
    pub files: Vec<CommitPath>,
    /// Set when `files` leaves paths out.
    pub truncated: bool,
    /// How many paths changed, those left out included, where that is known.
    pub total: usize,
}

pub enum IndexKind {
    File,
    Executable,
    Symlink,
}

impl IndexKind {
    pub(super) fn mode(&self) -> Mode {
        match self {
            Self::File => Mode::FILE,
            Self::Executable => Mode::FILE_EXECUTABLE,
            Self::Symlink => Mode::SYMLINK,
        }
    }
}

pub struct IndexedFile {
    pub bytes: Vec<u8>,
    pub kind: IndexKind,
}

/// A path's old and new bytes, `None` for a side without the file.
pub type BlobSides = (Option<Vec<u8>>, Option<Vec<u8>>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitPath {
    pub relative: String,
    /// The path a rename moved the file from, in the parent.
    pub from: Option<String>,
    pub mark: GitMark,
    /// Lines the commit added to and removed from the path. `None` for a
    /// binary file, which has no lines to count.
    pub stats: Option<LineStats>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineStats {
    pub additions: u32,
    pub deletions: u32,
}

/// The tips a history walk starts from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistorySource {
    /// `HEAD` and the branch the checked-out branch tracks, if any.
    Auto,
    /// Every local branch, and `HEAD`.
    Local,
    /// Every local branch and the branch each tracks, and `HEAD`.
    Tracked,
    /// Every local branch, remote-tracking branch and tag, and `HEAD`, but
    /// for the remote-tracking branches of `hidden_remotes`.
    All { hidden_remotes: Vec<String> },
    /// One branch, remote-tracking branch or tag, by short or full name.
    Ref(String),
}

impl HistorySource {
    /// [`HistorySource::All`] with every remote shown.
    pub fn all() -> Self {
        Self::All {
            hidden_remotes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefKind {
    /// The checked-out branch, or `HEAD` itself when it is detached.
    Head,
    Branch,
    Remote,
    Tag,
}

/// A name pointing at a commit. Ordered by kind first, so a commit lists the
/// checked-out branch before its other branches, remotes and tags.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Ref {
    pub kind: RefKind,
    /// Short form: `main`, `origin/main`, `v1.0`, or `HEAD` when detached.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCommit {
    #[serde(flatten)]
    pub commit: Commit,
    pub refs: Vec<Ref>,
    /// Whether the commit sits at a shallow clone's edge, its parents never
    /// fetched.
    pub boundary: bool,
    /// Whether only remote-tracking branches reach the commit: no local
    /// branch, tag, `HEAD` or the branch the checked-out one tracks.
    pub remote_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPage {
    /// Children always before their parents, the newer commit first among
    /// those that could go next.
    pub commits: Vec<HistoryCommit>,
    /// Where the next page starts, or `None` once this page reached the end
    /// of the walk, which stops at [`HISTORY_WALK_LIMIT`] commits.
    pub next: Option<usize>,
    /// The commit `HEAD` points at; `None` before the first commit.
    pub head: Option<String>,
    /// Whether the repository is a shallow clone, so the walk may end before
    /// the first commit.
    pub shallow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphPage {
    #[serde(flatten)]
    pub history: HistoryPage,
    /// One row per commit of the page, and the incoming and outgoing rows
    /// among them.
    pub layout: GraphLayout,
    pub upstream: Option<Upstream>,
}

/// The branch the checked-out branch tracks, and how the two have moved apart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upstream {
    /// Short form, such as `origin/main`.
    pub name: String,
    /// The commit the tracking branch points at; `None` when it is gone, as
    /// after the remote branch was deleted and pruned.
    pub tip: Option<String>,
    /// Commits on the branch the upstream does not have.
    pub ahead: usize,
    /// Commits on the upstream the branch does not have.
    pub behind: usize,
    pub merge_base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefTarget {
    pub name: String,
    /// The commit the ref points at, an annotated tag peeled to it.
    pub target: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refs {
    pub branches: Vec<RefTarget>,
    pub remotes: Vec<RefTarget>,
    pub tags: Vec<RefTarget>,
    /// The checked-out branch, also before its first commit; `None` when
    /// `HEAD` is detached.
    pub current: Option<String>,
    /// Set when the lists leave names out, as a repository with more refs than one answer holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// A branch, remote branch or tag an operation names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedRef {
    pub kind: RefKind,
    pub name: String,
    /// The commit the ref points at, an annotated tag peeled to it. `None` where it points at
    /// another kind of object, or at nothing the repository holds.
    pub commit: Option<String>,
}

/// The refs that exist of those an operation names, and the checked-out branch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedRefs {
    pub found: Vec<NamedRef>,
    /// The checked-out branch, also before its first commit; `None` when `HEAD` is detached.
    pub current: Option<String>,
}

impl NamedRefs {
    /// Whether a ref of `kind` named `name` exists.
    pub fn has(&self, kind: RefKind, name: &str) -> bool {
        self.found
            .iter()
            .any(|found| found.kind == kind && found.name == name)
    }

    /// The commit of the first of the local branch, remote branch and tag named `name` that
    /// points at one.
    pub fn commit(&self, name: &str) -> Option<&str> {
        [RefKind::Branch, RefKind::Remote, RefKind::Tag]
            .into_iter()
            .find_map(|kind| {
                self.found
                    .iter()
                    .find(|found| found.kind == kind && found.name == name)?
                    .commit
                    .as_deref()
            })
    }
}

/// Every branch and remote branch beside the branch it tracks and beside the
/// repository's default branch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchStates {
    /// The branch the others merge into, such as `origin/main`; `None` when
    /// nothing names one and neither `main` nor `master` exists.
    pub default: Option<RefTarget>,
    pub branches: Vec<BranchState>,
    /// Set when `branches` leaves some out, as a repository with more than one answer holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchState {
    pub name: String,
    /// [`RefKind::Branch`] or [`RefKind::Remote`].
    pub kind: RefKind,
    /// How a local branch and the branch it tracks moved apart; `None` when it
    /// tracks nothing that exists.
    pub upstream: Option<Divergence>,
    /// Where the branch stands against the default branch; `None` for the
    /// default branch, its copies, and a branch at its tip.
    pub base: Option<BaseState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Divergence {
    pub name: String,
    /// Each count stops past [`MAX_DIVERGENCE`].
    pub ahead: usize,
    pub behind: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum BaseState {
    /// The default branch has every commit of the branch.
    Merged,
    /// The branch has `ahead` commits the default branch lacks, counting no
    /// further than past [`MAX_DIVERGENCE`].
    Unmerged { ahead: usize },
    /// The branch shares no history with the default branch.
    Orphaned,
}

/// One entry of the stash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stash {
    /// The `n` of `stash@{n}`, which shifts as newer entries come and go.
    pub index: usize,
    /// The stash commit, which names the entry for as long as it exists.
    pub id: String,
    pub message: String,
    /// The branch it was made on; `None` for a detached `HEAD`.
    pub branch: Option<String>,
    /// Seconds since the Unix epoch.
    pub committed: i64,
}

/// Where `HEAD` stands against another commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diverged {
    pub head: String,
    pub base: String,
    /// Commits `HEAD` reaches that the other does not.
    pub ahead: usize,
    /// Commits the other reaches that `HEAD` does not.
    pub behind: usize,
}

/// One commit of a walk, as much as ordering it needs.
struct Node {
    id: ObjectId,
    parents: ParentIds,
    time: i64,
}

/// A walk in topological order, with every ref pointing into the repository.
struct Topology {
    nodes: Vec<Node>,
    refs: HashMap<ObjectId, Vec<Ref>>,
    head: Option<ObjectId>,
    /// The walked commits only remote-tracking branches reach.
    remote_only: HashSet<ObjectId>,
}

#[derive(Clone)]
pub struct Repo {
    git_dir: PathBuf,
    common_dir: PathBuf,
    workdir: PathBuf,
}

impl Repo {
    /// Walks up from `root` looking for a repository, so opening a workbench
    /// inside a subdirectory still finds it.
    #[expect(
        clippy::disallowed_methods,
        reason = "a metadata helper: finds the repository's paths"
    )]
    pub fn discover(root: &Path) -> Result<Self, ScmError> {
        let repo = workcell_git::discover(root).map_err(read_error)?;
        Self::at(&repo).ok_or_else(|| ScmError::NotARepository(root.to_path_buf()))
    }

    /// `repo` by its git directory and worktree, `None` without a worktree.
    pub(super) fn at(repo: &Repository) -> Option<Self> {
        Some(Self {
            git_dir: repo.git_dir().to_path_buf(),
            common_dir: repo.common_dir().to_path_buf(),
            workdir: repo.workdir()?.to_path_buf(),
        })
    }

    /// A fresh handle for every operation. `gix` answers `index()` from a
    /// snapshot it keeps until the file's modification time moves on, and a
    /// pane that stages and then reads straight back beats that clock: a shared
    /// handle would report the index it staged against.
    #[expect(
        clippy::disallowed_methods,
        reason = "the open of the metadata helpers and index writes, which read no objects; the reads behind it run in the git engine"
    )]
    fn open(&self) -> Result<Repository, ScmError> {
        workcell_git::open(&self.git_dir).map_err(read_error)
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    pub(super) fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// The canonical git directory every worktree of the repository shares,
    /// which names the repository whichever worktree it is opened from.
    pub fn common_dir(&self) -> Result<PathBuf, ScmError> {
        self.common_dir.canonicalize().map_err(read_error)
    }

    /// The kind of hash the repository names its objects by.
    pub(in crate::scm) fn object_hash(&self) -> Result<HashKind, ScmError> {
        Ok(self.open()?.object_hash())
    }

    /// Whether the repository is a shallow clone, missing the history past
    /// its edge.
    pub fn shallow(&self) -> Result<bool, ScmError> {
        self.open()?.is_shallow().map_err(read_error)
    }

    /// Whether commit `id` sits at a shallow clone's edge, its parents never
    /// fetched.
    pub fn boundary(&self, id: &str) -> Result<bool, ScmError> {
        let id = ObjectId::from_hex(id.as_bytes()).map_err(read_error)?;
        let edge = self.open()?.shallow_commits().map_err(read_error)?;
        Ok(edge.is_some_and(|edge| edge.contains(&id)))
    }

    pub fn head_label(&self) -> Option<String> {
        head_label(&self.open().ok()?)
    }

    #[cfg(test)]
    pub(in crate::scm) fn status(&self) -> Result<Vec<Change>, ScmError> {
        self.status_on(None)
    }

    /// [`Self::status`] checking tracked files for modification on at most `threads` threads,
    /// or on as many as gix picks for this system.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(super) fn status_on(&self, threads: Option<usize>) -> Result<Vec<Change>, ScmError> {
        let repo = self.open()?;
        let platform = repo
            .status(gix::progress::Discard)
            .map_err(read_error)?
            .untracked_files(untracked_files(&repo))
            .index_worktree_rewrites(Rewrites::default())
            .index_worktree_options_mut(|options| {
                if threads.is_some() {
                    options.thread_limit = threads;
                }
            })
            .tree_index_track_renames(TrackRenames::Given(Rewrites::default()));

        let mut changes = Vec::new();
        for item in platform.into_iter(None).map_err(read_error)? {
            let item = item.map_err(read_error)?;
            let relative = item.location().to_str_lossy().into_owned();
            let (staged, (mark, from), repository) = match &item {
                gix::status::Item::TreeIndex(change) => (true, staged_mark(change), false),
                gix::status::Item::IndexWorktree(change) => match worktree_mark(change) {
                    Some(marked) => (false, marked, is_repository(change)),
                    None => continue,
                },
            };
            changes.push(Change {
                path: self.workdir.join(&relative),
                relative,
                from: from.map(|from| from.to_str_lossy().into_owned()),
                staged,
                mark,
                repository,
            });
        }
        changes.sort_by(|a, b| {
            b.staged
                .cmp(&a.staged)
                .then_with(|| a.relative.cmp(&b.relative))
        });
        Ok(changes)
    }

    #[cfg(test)]
    pub(in crate::scm) fn log(&self) -> Result<Vec<Commit>, ScmError> {
        let mut commits = self.log_page(0, LOG_LIMIT)?;
        for commit in &mut commits {
            commit.id.truncate(ID_LENGTH);
            for parent in &mut commit.parents {
                parent.truncate(ID_LENGTH);
            }
        }
        Ok(commits)
    }

    pub(in crate::scm) fn log_page(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<Commit>, ScmError> {
        let repo = self.open()?;
        let Ok(head) = repo.head_id() else {
            return Ok(Vec::new());
        };
        let walk = head.ancestors().all().map_err(read_error)?;

        walk.skip(offset)
            .take(limit.min(LOG_LIMIT))
            .map(|info| commit_of(&repo, info.map_err(read_error)?.id))
            .collect()
    }

    #[cfg(test)]
    /// One page of the history `source` reaches, in topological order, each
    /// commit with the refs that point at it whichever source asked.
    pub(in crate::scm) fn history(
        &self,
        source: &HistorySource,
        offset: usize,
        limit: usize,
    ) -> Result<HistoryPage, ScmError> {
        let repo = self.open()?;
        page_of(&repo, &mut topology(&repo, source)?, offset, limit)
    }

    /// A page of [`Repo::history`] with its graph laid out. The layout runs
    /// from the first commit whatever the page, so lanes and colours agree
    /// from one page to the next.
    pub(in crate::scm) fn graph(
        &self,
        source: &HistorySource,
        offset: usize,
        limit: usize,
    ) -> Result<GraphPage, ScmError> {
        let repo = self.open()?;
        let mut topology = topology(&repo, source)?;
        let remotes: Vec<String> = repo
            .remote_names()
            .iter()
            .map(|name| name.to_string())
            .collect();
        let lane_names: HashMap<String, String> = topology
            .refs
            .iter()
            .filter_map(|(id, refs)| Some((id.to_string(), lane_name(refs, &remotes)?.to_owned())))
            .collect();
        let mut history = page_of(&repo, &mut topology, offset, limit)?;
        let upstream = self.upstream()?;
        let end = offset + history.commits.len();
        let lineage = lineage(&repo, &topology.nodes, end);
        let commits: Vec<GraphCommit<'_>> = lineage
            .iter()
            .map(|(id, parents)| GraphCommit { id, parents })
            .collect();
        let remote_only: HashSet<String> = topology
            .remote_only
            .iter()
            .map(ObjectId::to_string)
            .collect();
        let head = history.head.clone();
        let context = GraphContext {
            head: head.as_deref(),
            upstream: upstream.as_ref(),
            changes: *source == HistorySource::Auto,
            remote_only: Some(&remote_only),
            lane_names: Some(&lane_names),
        };
        let mut layout = graph::layout(&commits, &context, offset..end);
        let fitting = fitting(&history.commits, &layout.rows, MAX_GRAPH_PAGE_BYTES);
        if fitting < history.commits.len() {
            history.commits.truncate(fitting);
            history.next = Some(offset + fitting);
            layout = graph::layout(&commits, &context, offset..offset + fitting);
        }
        Ok(GraphPage {
            history,
            layout,
            upstream,
        })
    }

    /// The branch the checked-out branch tracks. `None` when `HEAD` is
    /// detached or the branch tracks nothing.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(in crate::scm) fn upstream(&self) -> Result<Option<Upstream>, ScmError> {
        let repo = self.open()?;
        let Some(branch) = repo.head_name().map_err(read_error)? else {
            return Ok(None);
        };
        let Some((name, tip)) = tracking(&repo, branch.as_ref()) else {
            return Ok(None);
        };
        let head = repo.head_id().ok().map(|id| id.detach());
        let (Some(tip), Some(head)) = (tip, head) else {
            return Ok(Some(Upstream {
                name,
                tip: tip.map(|tip| tip.to_string()),
                ahead: 0,
                behind: 0,
                merge_base: None,
            }));
        };
        Ok(Some(Upstream {
            name,
            tip: Some(tip.to_string()),
            ahead: count_hiding(&repo, head, tip)?,
            behind: count_hiding(&repo, tip, head)?,
            merge_base: repo
                .merge_base(head, tip)
                .map_err(read_error)?
                .map(|id| id.to_string()),
        }))
    }

    pub(in crate::scm) fn refs(&self) -> Result<Refs, ScmError> {
        let repo = self.open()?;
        let current = repo.head_name().map_err(read_error)?;
        let mut refs = Refs {
            current: current.map(|name| name.shorten().to_string()),
            ..Refs::default()
        };
        for (reference, id) in named_refs(&repo)? {
            let target = RefTarget {
                name: reference.name,
                target: id.to_string(),
            };
            match reference.kind {
                RefKind::Head | RefKind::Branch => refs.branches.push(target),
                RefKind::Remote => refs.remotes.push(target),
                RefKind::Tag => refs.tags.push(target),
            }
        }
        Ok(refs)
    }

    /// The branches, remote branches and tags named one of `names` that exist, each looked up
    /// by its full name, so no other ref is read.
    pub(in crate::scm) fn refs_named<'name>(
        &self,
        names: impl IntoIterator<Item = &'name str>,
    ) -> Result<NamedRefs, ScmError> {
        let repo = self.open()?;
        let current = repo.head_name().map_err(read_error)?;
        let names: BTreeSet<&str> = names.into_iter().collect();
        let mut found = Vec::new();
        for (kind, prefix) in [
            (RefKind::Branch, BRANCH_PREFIX),
            (RefKind::Remote, REMOTE_PREFIX),
            (RefKind::Tag, TAG_PREFIX),
        ] {
            for name in &names {
                let Ok(full_name) = FullName::try_from(format!("{prefix}{name}")) else {
                    continue;
                };
                let reference = match repo.try_find_reference(full_name.as_ref()) {
                    Ok(reference) => reference,
                    Err(error) if too_long_for_a_file(&error) => None,
                    Err(error) => return Err(read_error(error)),
                };
                let Some(mut reference) = reference.filter(|reference| {
                    reference.name() == full_name.as_ref()
                        && !matches!(reference.target(), TargetRef::Symbolic(_))
                }) else {
                    continue;
                };
                found.push(NamedRef {
                    kind,
                    name: (*name).to_owned(),
                    commit: peeled_commit(&repo, &mut reference).map(|id| id.to_string()),
                });
            }
        }
        Ok(NamedRefs {
            found,
            current: current.map(|name| name.shorten().to_string()),
        })
    }

    /// The branches, remote branches and tags naming the commit `id`, the checked-out branch
    /// first.
    pub(in crate::scm) fn refs_at(&self, id: &str) -> Result<Vec<Ref>, ScmError> {
        let id = ObjectId::from_hex(id.as_bytes()).map_err(read_error)?;
        let repo = self.open()?;
        let current = repo.head_name().map_err(read_error)?;
        let current = current.map(|name| name.shorten().to_string());
        let mut named: Vec<Ref> = named_refs(&repo)?
            .into_iter()
            .filter(|(_, target)| *target == id)
            .map(|(reference, _)| Ref {
                kind: match reference.kind {
                    RefKind::Branch if current.as_deref() == Some(&reference.name) => RefKind::Head,
                    kind => kind,
                },
                name: reference.name,
            })
            .collect();
        named.sort();
        Ok(named)
    }

    #[cfg(test)]
    /// Each branch and remote branch against its upstream and against the
    /// default branch. Each comparison reads at most [`COMPARE_BUDGET`]
    /// commits and leaves its state out past that, and comparisons of tips
    /// that have not moved are remembered from an earlier call.
    /// [`Repo::refs`] stays cheap for the operations that only need names.
    pub(in crate::scm) fn branch_states(&self) -> Result<BranchStates, ScmError> {
        let repo = self.open()?;
        let lineage = lineage_of(&repo, self.common_dir()?)?;
        states_of(repo, lineage)
    }

    /// [`Self::branch_states`] knowing the comparisons in `known` from an earlier call, and the
    /// comparisons it made that `known` lacked, so the process that asked remembers them.
    pub(super) fn branch_states_knowing(
        &self,
        known: Vec<KnownApart>,
    ) -> Result<(BranchStates, Vec<KnownApart>), ScmError> {
        let common_dir = self.common_dir()?;
        let before: HashSet<KnownApart> = known.iter().cloned().collect();
        remember(&common_dir, known)?;
        let repo = self.open()?;
        let lineage = lineage_of(&repo, common_dir.clone())?;
        let states = states_of(repo, lineage)?;
        let learned = remembered(&common_dir)
            .into_iter()
            .filter(|pair| !before.contains(pair))
            .collect();
        Ok((states, learned))
    }

    /// The checked-out branch, also before its first commit; `None` when
    /// `HEAD` is detached.
    pub fn current_branch(&self) -> Result<Option<String>, ScmError> {
        let repo = self.open()?;
        let current = repo.head_name().map_err(read_error)?;
        Ok(current.map(|name| name.shorten().to_string()))
    }

    /// When this worktree or any other last fetched, in Unix seconds. `None`
    /// before the first fetch.
    pub fn fetched_at(&self) -> Result<Option<u64>, ScmError> {
        let repo = self.open()?;
        let linked = fs::read_dir(repo.common_dir().join(LINKED_WORKTREES))
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()));
        Ok([repo.git_dir().to_owned(), repo.common_dir().to_owned()]
            .into_iter()
            .chain(linked)
            .filter_map(|dir| fs::metadata(dir.join(FETCH_HEAD)).ok()?.modified().ok())
            .filter_map(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_secs())
            .max())
    }

    /// The branch on `remote` that the remote-tracking branch `tracking`,
    /// such as `origin/main`, mirrors through the remote's fetch refspecs.
    /// `None` when no refspec maps a branch there.
    pub fn mirrored_branch(
        &self,
        remote: &str,
        tracking: &str,
    ) -> Result<Option<String>, ScmError> {
        let repo = self.open()?;
        let Ok(found) = repo.find_remote(remote) else {
            return Ok(None);
        };
        let tracking = format!("{REMOTE_PREFIX}{tracking}");
        Ok(found
            .refspecs(Direction::Fetch)
            .iter()
            .find_map(|spec| {
                let spec = spec.to_ref();
                mirrored(
                    spec.source()?.to_str().ok()?,
                    spec.destination()?.to_str().ok()?,
                    &tracking,
                )
            })
            .and_then(|source| source.strip_prefix(BRANCH_PREFIX).map(str::to_owned)))
    }

    /// Every configured remote by name, in name order.
    pub fn remote_names(&self) -> Result<Vec<String>, ScmError> {
        Ok(self
            .open()?
            .remote_names()
            .into_iter()
            .map(|name| name.to_string())
            .collect())
    }

    /// Whether git's config for the repository, the user's and the
    /// system's included, sets `key`.
    pub fn configured(&self, key: &str) -> Result<bool, ScmError> {
        Ok(self.open()?.config_snapshot().string(key).is_some())
    }

    /// The address the remote `name` fetches from as configured, before any
    /// rewrite, `None` when there is no such remote or it has none.
    pub fn remote_url(&self, name: &str) -> Result<Option<String>, ScmError> {
        let repo = self.open()?;
        let Some(Ok(remote)) = repo.try_find_remote_without_url_rewrite(name.as_bytes().as_bstr())
        else {
            return Ok(None);
        };
        Ok(remote
            .url(Direction::Fetch)
            .map(|url| url.to_bstring().to_string()))
    }

    /// Whether any remote fetches over SSH.
    pub fn uses_ssh(&self) -> Result<bool, ScmError> {
        let repo = self.open()?;
        Ok(repo.remote_names().iter().any(|name| {
            repo.find_remote(name.as_bstr()).is_ok_and(|remote| {
                remote
                    .url(Direction::Fetch)
                    .is_some_and(|url| url.scheme == Scheme::Ssh)
            })
        }))
    }

    /// The code host page of the remote the checked-out branch tracks, else of
    /// `origin`, else of the only remote. `None` when that remote has no web
    /// page or cannot be read.
    pub fn web_remote(&self) -> Result<Option<WebRemote>, ScmError> {
        let repo = self.open()?;
        let tracked = head_branch(&repo)
            .and_then(|branch| repo.branch_remote(branch.shorten(), Direction::Fetch));
        let remote = tracked.or_else(|| {
            let name = repo.remote_default_name(Direction::Fetch)?;
            Some(repo.find_remote(name.as_bstr()))
        });
        let remote = match remote {
            Some(Ok(remote)) => remote,
            Some(Err(error)) => {
                warn!(%error, "cannot read the remote to link commits to");
                return Ok(None);
            }
            None => return Ok(None),
        };
        Ok(remote.url(Direction::Fetch).and_then(WebRemote::from_url))
    }

    /// Every remote with a code host page, read from its fetch URL as
    /// configured, before any rewrite: first the remote [`Self::web_remote`]
    /// reads, then the rest by name.
    pub fn web_remotes(&self) -> Result<Vec<NamedWebRemote>, ScmError> {
        let repo = self.open()?;
        let tracked = head_branch(&repo)
            .and_then(|branch| repo.branch_remote_name(branch.shorten(), Direction::Fetch))
            .map(|name| name.as_symbol().map(str::to_owned));
        let first = tracked.unwrap_or_else(|| {
            repo.remote_default_name(Direction::Fetch)
                .map(|name| name.to_string())
        });
        let mut names: Vec<String> = repo
            .remote_names()
            .iter()
            .map(|name| name.to_string())
            .collect();
        if let Some(at) = names.iter().position(|name| Some(name) == first.as_ref()) {
            names[..=at].rotate_right(1);
        }
        Ok(names
            .into_iter()
            .filter_map(|name| {
                let remote = repo
                    .try_find_remote_without_url_rewrite(name.as_bytes().as_bstr())?
                    .ok()?;
                let web = remote.url(Direction::Fetch).and_then(WebRemote::from_url)?;
                Some(NamedWebRemote { name, web })
            })
            .collect())
    }

    /// The commit `revision` names, which is a full or abbreviated id or any
    /// other revision git understands.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(in crate::scm) fn commit(&self, revision: &str) -> Result<Commit, ScmError> {
        let repo = self.open()?;
        let id = repo
            .rev_parse_single(revision)
            .map_err(|_| ScmError::UnknownCommit(revision.to_owned()))?
            .detach();
        if !is_commit(&repo, id) {
            return Err(ScmError::UnknownCommit(revision.to_owned()));
        }
        commit_of(&repo, id)
    }

    /// The commit `HEAD` points at; `None` before the first commit.
    pub(in crate::scm) fn head_commit(&self) -> Result<Option<Commit>, ScmError> {
        let repo = self.open()?;
        let Ok(head) = repo.head_id() else {
            return Ok(None);
        };
        commit_of(&repo, head.detach()).map(Some)
    }

    /// The id `HEAD` points at as its refs name it, never peeled, so no object is read; `None`
    /// before the first commit.
    pub fn head_id(&self) -> Result<Option<String>, ScmError> {
        let repo = self.open()?;
        let head = repo.head().map_err(read_error)?;
        Ok(head.id().map(|id| id.to_string()))
    }

    /// Whether a merge is under way, which a commit concludes even when it
    /// records no change against `HEAD`.
    pub fn merging(&self) -> Result<bool, ScmError> {
        Ok(self
            .open()?
            .try_find_reference(MERGE_HEAD)
            .map_err(read_error)?
            .is_some())
    }

    /// The merge, cherry-pick, revert or rebase under way in this worktree.
    pub fn operation(&self) -> Result<Option<Operation>, ScmError> {
        Ok(self.open()?.state().and_then(|state| match state {
            InProgress::Merge => Some(Operation::Merge),
            InProgress::CherryPick | InProgress::CherryPickSequence => Some(Operation::CherryPick),
            InProgress::Revert | InProgress::RevertSequence => Some(Operation::Revert),
            InProgress::Rebase | InProgress::RebaseInteractive | InProgress::ApplyMailboxRebase => {
                Some(Operation::Rebase)
            }
            InProgress::ApplyMailbox | InProgress::Bisect => None,
        }))
    }

    /// Whether every commit of the local branch `name` is in its upstream, or
    /// in `HEAD` when it tracks nothing that exists, which is when
    /// `git branch -d` deletes it.
    pub(in crate::scm) fn branch_merged(&self, name: &str) -> Result<bool, ScmError> {
        let repo = self.open()?;
        let full = format!("{BRANCH_PREFIX}{name}");
        let reference = repo
            .try_find_reference(full.as_str())
            .map_err(read_error)?
            .ok_or_else(|| ScmError::UnknownRef(name.to_owned()))?;
        let tip = resolve(&repo, &full)?;
        let Some(into) = tracking(&repo, reference.name())
            .and_then(|(_, tip)| tip)
            .or_else(|| repo.head_id().ok().map(|id| id.detach()))
        else {
            return Ok(false);
        };
        Ok(count_hiding(&repo, tip, into)? == 0)
    }

    /// The stash, newest first, as `stash@{index}` numbers it.
    pub fn stashes(&self) -> Result<Vec<Stash>, ScmError> {
        let repo = self.open()?;
        let Some(reference) = repo.try_find_reference(STASH_REF).map_err(read_error)? else {
            return Ok(Vec::new());
        };
        let mut log = reference.log_iter();
        let Some(lines) = log.rev().map_err(read_error)? else {
            return Ok(Vec::new());
        };
        lines
            .enumerate()
            .map(|(index, line)| Ok(stash_of(index, &line.map_err(read_error)?)))
            .collect()
    }

    /// Every path a commit changed against its first parent, how, and by how
    /// many lines. The blobs are read only to count those lines: the text a
    /// reader sees is fetched for the one path they open.
    ///
    /// A root commit is read against the empty tree, so the first commit of a
    /// repository lists its files rather than failing.
    pub(in crate::scm) fn commit_files(&self, id: &str) -> Result<CommitFiles, ScmError> {
        let repo = self.open()?;
        let (tree, parent) = self.sides_of(&repo, id)?;
        tree_files(&repo, &parent, &tree)
    }

    /// Every path that differs between the trees of `base` and `head`, the
    /// way [`Repo::commit_files`] lists one commit's: what a branch brought
    /// in since it left `base`, when `base` is where the two met.
    pub(in crate::scm) fn range_files(
        &self,
        base: &str,
        head: &str,
    ) -> Result<CommitFiles, ScmError> {
        let repo = self.open()?;
        let (old, _) = self.sides_of(&repo, base)?;
        let (new, _) = self.sides_of(&repo, head)?;
        tree_files(&repo, &old, &new)
    }

    #[cfg(test)]
    /// The two sides of one path a commit touched. A path absent from a side
    /// reads as empty, which is what an addition and a deletion are. A renamed
    /// path's old side is read at `from`.
    pub(in crate::scm) fn commit_sides(
        &self,
        id: &str,
        relative: &str,
        from: Option<&str>,
    ) -> Result<(String, String), ScmError> {
        let repo = self.open()?;
        let (mut tree, mut parent) = self.sides_of(&repo, id)?;
        let old = entry_id(&mut parent, from.unwrap_or(relative))?;
        let new = entry_id(&mut tree, relative)?;
        Ok((blob_text(&repo, old)?, blob_text(&repo, new)?))
    }

    /// A commit's tree and the tree it is read against, which is its first
    /// parent's or the empty one. Past a shallow clone's edge the parent was
    /// never fetched, so the commit reads as adding every file it has.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    fn sides_of<'a>(
        &self,
        repo: &'a Repository,
        id: &str,
    ) -> Result<(gix::Tree<'a>, gix::Tree<'a>), ScmError> {
        let object = repo.rev_parse_single(id).map_err(read_error)?;
        let commit = repo.find_commit(object).map_err(read_error)?;
        let tree = commit.tree().map_err(read_error)?;
        let parent = match commit
            .parent_ids()
            .next()
            .filter(|parent| repo.has_object(parent))
        {
            Some(parent) => repo
                .find_commit(parent)
                .map_err(read_error)?
                .tree()
                .map_err(read_error)?,
            None => repo.empty_tree(),
        };
        Ok((tree, parent))
    }

    #[cfg(test)]
    /// The two sides of a change, as text. `staged` picks `HEAD` against the
    /// index; otherwise it is the index against what is on disk. A conflicted
    /// path has no index entry of its own, so what is on disk is read against
    /// `HEAD`, which is our side of the merge. A renamed path's old side is
    /// read at `from`.
    pub(in crate::scm) fn sides(
        &self,
        relative: &str,
        from: Option<&str>,
        staged: bool,
    ) -> Result<(String, String), ScmError> {
        self.refuse_repository(relative)?;
        let repo = self.open()?;
        let path: &BStr = relative.into();
        let before = from.unwrap_or(relative);
        if staged {
            let old = self.head_blob(&repo, before)?.unwrap_or_default();
            let new = self.index_blob(&repo, path)?.unwrap_or_default();
            return Ok((old, new));
        }
        let old = match self.index_blob(&repo, before.into())? {
            Some(old) => old,
            None if is_conflicted(&repo, path)? => {
                self.head_blob(&repo, relative)?.unwrap_or_default()
            }
            None => String::new(),
        };
        let new = fs::read_to_string(self.workdir.join(relative)).unwrap_or_default();
        Ok((old, new))
    }

    pub fn stage(&self, relative: &str) -> Result<(), ScmError> {
        self.refuse_repository(relative)?;
        let repo = self.open()?;
        let path = self.workdir.join(relative);
        let file = match fs::symlink_metadata(&path) {
            Err(_) => None,
            Ok(metadata) => {
                let id = repo
                    .write_blob_stream(
                        fs::File::open(&path)
                            .map_err(|error| ScmError::Write(error.to_string()))?,
                    )
                    .map_err(|error| ScmError::Write(error.to_string()))?
                    .detach();
                let stat = gix::index::fs::Metadata::from_path_no_follow(&path)
                    .ok()
                    .and_then(|meta| Stat::from_fs(&meta).ok())
                    .unwrap_or_default();
                Some((id, file_mode(&metadata), stat))
            }
        };
        self.update_index(&repo, relative, file)
    }

    pub fn stage_bytes(&self, relative: &str, file: Option<IndexedFile>) -> Result<(), ScmError> {
        let repo = self.open()?;
        let file = file
            .map(|file| {
                let id = repo
                    .write_blob(file.bytes)
                    .map_err(|error| ScmError::Write(error.to_string()))?
                    .detach();
                Ok::<_, ScmError>((id, file.kind.mode(), Stat::default()))
            })
            .transpose()?;
        self.update_index(&repo, relative, file)
    }

    fn update_index(
        &self,
        repo: &Repository,
        relative: &str,
        file: Option<(ObjectId, Mode, Stat)>,
    ) -> Result<(), ScmError> {
        self.edit_index(repo, |index| {
            set_entry(index, relative, file);
            Ok(())
        })
    }

    /// Reads the index, lets `edit` change it and writes it back, all while
    /// holding `index.lock`. Taking the lock first means a write from another
    /// git process is never overwritten by one that started from an older
    /// index, and waiting for it means a `git status` refreshing stat data at
    /// the same moment delays the write rather than failing it.
    fn edit_index(
        &self,
        repo: &Repository,
        edit: impl FnOnce(&mut gix::index::File) -> Result<(), ScmError>,
    ) -> Result<(), ScmError> {
        let mut locked = self.lock_index(repo, None)?;
        edit(&mut locked.index)?;
        locked.write()
    }

    /// `HEAD`'s commit and every stage the index holds of each of `paths`, read before the git
    /// engine reads what a write starts from.
    pub(super) fn basis(&self, repo: &Repository, paths: &[&str]) -> Result<Basis, ScmError> {
        let index = self.open_index(repo)?;
        Ok(Basis {
            head: head_commit_id(repo)?,
            entries: paths
                .iter()
                .map(|path| ((*path).to_owned(), staged(&index, path)))
                .collect(),
        })
    }

    /// Takes `index.lock` and reads the index it guards, refused as [`ScmError::Changed`] unless
    /// `basis` still stands. Dropping the lock unwritten leaves the index as it was.
    pub(super) fn lock_index(
        &self,
        repo: &Repository,
        basis: Option<&Basis>,
    ) -> Result<IndexLock, ScmError> {
        #[cfg(test)]
        if basis.is_some()
            && let Some(meanwhile) = MEANWHILE.with_borrow_mut(Option::take)
        {
            meanwhile();
        }
        let lock = LockFile::acquire_to_update_resource(
            repo.index_path(),
            Fail::AfterDurationWithBackoff(INDEX_LOCK_WAIT),
            None,
            SharedPermissions::Umask,
        )
        .map_err(write_error)?;
        let index = self.open_index(repo)?;
        if let Some(basis) = basis {
            if head_commit_id(repo)? != basis.head {
                return Err(ScmError::Changed(HEAD.to_owned()));
            }
            if let Some((path, _)) = basis
                .entries
                .iter()
                .find(|(path, entries)| staged(&index, path) != *entries)
            {
                return Err(ScmError::Changed(path.clone()));
            }
        }
        Ok(IndexLock { lock, index })
    }

    pub(super) fn indexed_file(&self, relative: &str) -> Result<Option<IndexedFile>, ScmError> {
        let repo = self.open()?;
        let index = self.open_index(&repo)?;
        index
            .entry_by_path_and_stage(relative.into(), Stage::Unconflicted)
            .map(|entry| {
                Ok(IndexedFile {
                    bytes: bounded_blob(&repo, entry.id)?,
                    kind: index_kind(entry.mode),
                })
            })
            .transpose()
    }

    /// The bytes of both sides of a change, read as [`Self::sides`] reads
    /// them, `None` for a side without the file.
    pub(in crate::scm) fn side_bytes(
        &self,
        relative: &str,
        from: Option<&str>,
        staged: bool,
    ) -> Result<BlobSides, ScmError> {
        self.refuse_repository(relative)?;
        let before = from.unwrap_or(relative);
        let indexed = |path| Ok::<_, ScmError>(self.indexed_file(path)?.map(|file| file.bytes));
        if staged {
            return Ok((self.head_bytes(before)?, indexed(relative)?));
        }
        let old = match indexed(before)? {
            Some(old) => Some(old),
            None if is_conflicted(&self.open()?, relative.into())? => self.head_bytes(relative)?,
            None => None,
        };
        Ok((old, self.working_bytes(relative)?))
    }

    /// The path's bytes at `HEAD`, `None` when `HEAD` has no such file.
    pub(in crate::scm) fn head_bytes(&self, relative: &str) -> Result<Option<Vec<u8>>, ScmError> {
        let repo = self.open()?;
        optional_blob(&repo, head_entry(&repo, relative)?.map(|(id, _)| id))
    }

    /// Whether `.gitattributes` keep the path out of text diffs: `binary`,
    /// or `diff` unset. A `diff=<driver>` names a textconv driver, which this
    /// never runs, so the file still diffs as its bytes decode.
    pub(in crate::scm) fn diff_unset(&self, relative: &str) -> Result<bool, ScmError> {
        let repo = self.open()?;
        let index = repo.index_or_empty().map_err(read_error)?;
        let mut stack = repo
            .attributes_only(&index, AttributeSource::WorktreeThenIdMapping)
            .map_err(read_error)?;
        let mut outcome = stack.selected_attribute_matches([DIFF_ATTRIBUTE]);
        stack
            .at_entry(relative, None)
            .map_err(read_error)?
            .matching_attributes(&mut outcome);
        Ok(outcome
            .iter_selected()
            .any(|matched| matched.assignment.state == StateRef::Unset))
    }

    /// One path's side before and after `commit`, `None` for a side
    /// without the file.
    pub(in crate::scm) fn commit_bytes(
        &self,
        commit: &str,
        relative: &str,
        from: Option<&str>,
    ) -> Result<BlobSides, ScmError> {
        let repo = self.open()?;
        let (mut new, mut old) = self.sides_of(&repo, commit)?;
        let before = entry_id(&mut old, from.unwrap_or(relative))?;
        Ok((
            optional_blob(&repo, before)?,
            optional_blob(&repo, entry_id(&mut new, relative)?)?,
        ))
    }

    /// One path's side at `base` and at `head`, its `base` side read at
    /// `from` when it was renamed, `None` for a side without the file.
    pub(in crate::scm) fn range_sides(
        &self,
        base: &str,
        head: &str,
        relative: &str,
        from: Option<&str>,
    ) -> Result<BlobSides, ScmError> {
        let repo = self.open()?;
        let (mut old, _) = self.sides_of(&repo, base)?;
        let (mut new, _) = self.sides_of(&repo, head)?;
        Ok((
            optional_blob(&repo, entry_id(&mut old, from.unwrap_or(relative))?)?,
            optional_blob(&repo, entry_id(&mut new, relative)?)?,
        ))
    }

    /// Points the index entry back at `HEAD`, putting back one a staged
    /// deletion or rename removed, and dropping one `HEAD` never had. The stat
    /// is zeroed so the next status re-reads the file rather than trusting a
    /// stat that described the staged content.
    pub fn unstage(&self, relative: &str) -> Result<(), ScmError> {
        self.unstage_all(&[relative])
    }

    /// [`Self::unstage`] for each of `paths`, all of them or none: their `HEAD` entries are read
    /// in the git engine first, and the index is written once, only while `HEAD` and every entry
    /// of `paths` are what they were before that read.
    pub fn unstage_all(&self, paths: &[&str]) -> Result<(), ScmError> {
        let repo = self.open()?;
        let basis = self.basis(&repo, paths)?;
        let asks: Vec<_> = paths.iter().map(|path| (EntryAt::Head, *path)).collect();
        let heads = self.entries(&basis, &asks, None)?;
        let mut locked = self.lock_index(&repo, Some(&basis))?;
        for (relative, head) in paths.iter().zip(heads) {
            let file = head.map(|head| (head.id, head.mode, Stat::default()));
            set_entry(&mut locked.index, relative, file);
        }
        locked.write()
    }

    /// The entries `asks` names, read in the git engine, `HEAD`'s at the commit `basis` names,
    /// with the bytes of their blobs up to `limit` when it is given.
    pub(super) fn entries(
        &self,
        basis: &Basis,
        asks: &[(EntryAt, &str)],
        limit: Option<u64>,
    ) -> Result<Vec<Option<Entry>>, ScmError> {
        Engine::current().entries(
            &Checked::worktree(self)?,
            basis.head_name().as_deref(),
            asks,
            limit,
            &|| false,
        )
    }

    /// Refuses a path that is another repository: reading, staging or
    /// discarding it as a file would fail, or delete a whole clone.
    pub fn refuse_repository(&self, relative: &str) -> Result<(), ScmError> {
        nested_repository(&self.workdir, relative)
    }

    /// What the index and the working tree hold of each of `paths` now, which a
    /// [`Self::discard`] of them goes ahead from only while it still stands.
    pub fn seen(&self, paths: &[&str]) -> Result<Vec<Seen>, ScmError> {
        let index = self.open_index(&self.open()?)?;
        paths
            .iter()
            .map(|path| {
                Ok(Seen {
                    relative: (*path).to_owned(),
                    entries: staged(&index, path),
                    worktree: Stamp::of(&self.workdir.join(path))?,
                })
            })
            .collect()
    }

    /// Puts the index's content of each path `seen` names back on disk, which is what makes a
    /// discarded change disappear from both listings at once, and removes a file the index has
    /// no entry of. All of them or none: every blob is read in the git engine into a folder of
    /// the git directory first, and the files are replaced while `index.lock` is held, only
    /// while the index holds what it held before that read and each file on disk is what was
    /// there then. Refuses as [`ScmError::Changed`] a path the index or the working tree moved
    /// away from what `seen` holds, and a path with a merge conflict, which the index holds no
    /// content of its own for.
    pub fn discard(&self, seen: &[Seen]) -> Result<(), ScmError> {
        let paths: Vec<&str> = seen.iter().map(Seen::relative).collect();
        for path in &paths {
            self.refuse_repository(path)?;
        }
        let root = Root::new(&self.workdir).map_err(write_error)?;
        let repo = self.open()?;
        let basis = self.basis(&repo, &paths)?;
        if let Some(path) = paths.iter().find(|path| basis.conflicted(path)) {
            return Err(ScmError::Unmerged((*path).to_owned()));
        }
        let expected = paths
            .iter()
            .map(|path| root.present(path))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| file_error(&root, error))?;
        // After `expected`, so a file written while it was hashed is refused here.
        for (seen, (_, entries)) in seen.iter().zip(&basis.entries) {
            if seen.entries != *entries
                || seen.worktree != Stamp::of(&self.workdir.join(&seen.relative))?
            {
                return Err(ScmError::Changed(seen.relative.clone()));
            }
        }
        let prepared = Builder::new()
            .prefix(DISCARD_PREFIX)
            .tempdir_in(&self.git_dir)
            .map_err(write_error)?;
        let asks: Vec<_> = paths.iter().map(|path| (EntryAt::Index, *path)).collect();
        let mut blobs = Vec::with_capacity(paths.len());
        Engine::current().entries_each(
            &Checked::worktree(self)?,
            None,
            &asks,
            Some(MAX_RESTORED_BYTES),
            &|| false,
            |entries| {
                for entry in entries {
                    blobs.push(match entry {
                        None => None,
                        Some(entry) => {
                            let blob = prepared.path().join(blobs.len().to_string());
                            fs::write(&blob, entry.bytes.unwrap_or_default())
                                .map_err(write_error)?;
                            Some((blob, entry.mode))
                        }
                    });
                }
                Ok::<_, ScmError>(())
            },
        )?;
        let mut swaps = Vec::with_capacity(paths.len());
        for ((path, expected), blob) in paths.iter().zip(expected).zip(blobs) {
            let replacement = match blob {
                None => Replacement::Missing,
                Some((blob, Mode::SYMLINK)) => {
                    Replacement::Symlink(fs::read(blob).map_err(write_error)?)
                }
                Some((blob, mode)) => Replacement::File {
                    contents: Box::new(fs::File::open(blob).map_err(write_error)?),
                    executable: mode == Mode::FILE_EXECUTABLE,
                },
            };
            swaps.push(Swap {
                relative: (*path).to_owned(),
                expected,
                replacement,
            });
        }
        let _locked = self.lock_index(&repo, Some(&basis))?;
        root.swap(swaps)
            .map_err(|error| file_error(&root, error))?
            .keep();
        Ok(())
    }

    fn open_index(&self, repo: &Repository) -> Result<gix::index::File, ScmError> {
        let path = repo.index_path();
        let mut index = match path.exists() {
            true => repo
                .open_index()
                .map_err(|error| ScmError::Write(error.to_string()))?,
            false => gix::index::File::from_state(gix::index::State::new(repo.object_hash()), path),
        };
        // The cached tree describes the index as it was; leaving it behind
        // would let the next reader answer from a tree that no longer matches.
        index.remove_tree();
        Ok(index)
    }

    #[cfg(test)]
    fn head_blob(&self, repo: &Repository, relative: &str) -> Result<Option<String>, ScmError> {
        let Some((id, _)) = head_entry(repo, relative)? else {
            return Ok(None);
        };
        Ok(Some(text_of(repo, id)?))
    }

    #[cfg(test)]
    fn index_blob(&self, repo: &Repository, path: &BStr) -> Result<Option<String>, ScmError> {
        let Some(bytes) = self.index_blob_bytes(repo, path)? else {
            return Ok(None);
        };
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    #[cfg(test)]
    #[expect(
        clippy::disallowed_methods,
        reason = "test-only: reads the blob a test checks"
    )]
    fn index_blob_bytes(
        &self,
        repo: &Repository,
        path: &BStr,
    ) -> Result<Option<Vec<u8>>, ScmError> {
        let index = repo.index_or_empty().map_err(read_error)?;
        let Some(entry) = index.entry_by_path_and_stage(path, Stage::Unconflicted) else {
            return Ok(None);
        };
        let object = repo.find_object(entry.id).map_err(read_error)?;
        Ok(Some(object.data.clone()))
    }
}

/// One stage of a path in the index.
type Staged = (Stage, ObjectId, Mode);

/// What [`Repo::seen`] read of one path: its index entries, and what stood in the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    relative: String,
    entries: Vec<Staged>,
    worktree: Option<Stamp>,
}

impl Seen {
    pub fn relative(&self) -> &str {
        &self.relative
    }
}

/// Enough of a working-tree entry's metadata to tell that it was written, replaced or retyped
/// since, without reading it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    kind: fs::FileType,
    len: u64,
    modified: Option<SystemTime>,
    /// Device, inode, change time and mode, which no write leaves as they were.
    #[cfg(unix)]
    changed: (u64, u64, i64, i64, u32),
}

impl Stamp {
    /// The stamp of what stands at `path`, `None` where nothing does.
    fn of(path: &Path) -> Result<Option<Self>, ScmError> {
        let metadata = match fs::symlink_metadata(path) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(read_error(error)),
            Ok(metadata) => metadata,
        };
        Ok(Some(Self {
            kind: metadata.file_type(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            changed: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
                metadata.mode(),
            ),
        }))
    }
}

/// What a write's preparation starts from: `HEAD`'s commit and every stage the index holds of
/// each path it writes. The write goes ahead only while all of it still stands.
pub(super) struct Basis {
    pub(super) head: Option<ObjectId>,
    entries: Vec<(String, Vec<Staged>)>,
}

impl Basis {
    /// Whether the index held more than its own entry of `relative`.
    pub(super) fn conflicted(&self, relative: &str) -> bool {
        self.entries
            .iter()
            .filter(|(path, _)| path == relative)
            .flat_map(|(_, entries)| entries)
            .any(|(stage, ..)| *stage != Stage::Unconflicted)
    }

    /// The blob and mode the index held at `stage` of `relative`.
    pub(super) fn stage(&self, relative: &str, stage: Stage) -> Option<(ObjectId, Mode)> {
        self.entries
            .iter()
            .filter(|(path, _)| path == relative)
            .flat_map(|(_, entries)| entries)
            .find(|(at, ..)| *at == stage)
            .map(|(_, id, mode)| (*id, *mode))
    }

    /// `HEAD`'s commit as the git engine names it.
    pub(super) fn head_name(&self) -> Option<String> {
        self.head.map(|id| id.to_string())
    }
}

/// `index.lock` held, and the index as it stood once it was taken.
pub(super) struct IndexLock {
    lock: LockFile,
    pub(super) index: gix::index::File,
}

impl IndexLock {
    /// Writes the index back and lets go of the lock.
    pub(super) fn write(self) -> Result<(), ScmError> {
        #[cfg(test)]
        if FAIL_INDEX_WRITE.take() {
            return Err(ScmError::Write(INDEX_WRITE_FAILED.to_owned()));
        }
        let mut out = BufWriter::new(self.lock);
        self.index
            .write_to(&mut out, gix::index::write::Options::default())
            .map_err(write_error)?;
        out.into_inner()
            .map_err(|error| write_error(error.error()))?
            .commit()
            .map_err(write_error)?;
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    /// What a test makes happen once a write is prepared, just before it takes `index.lock`.
    pub(super) static MEANWHILE: RefCell<Option<Box<dyn FnOnce()>>> =
        const { RefCell::new(None) };
    /// Whether the next index write a test makes fails once the lock is taken and the index read.
    pub(super) static FAIL_INDEX_WRITE: Cell<bool> = const { Cell::new(false) };
}

fn staged(index: &gix::index::File, relative: &str) -> Vec<Staged> {
    index
        .entry_range(relative.into())
        .map(|range| {
            index.entries()[range]
                .iter()
                .map(|entry| (entry.stage(), entry.id, entry.mode))
                .collect()
        })
        .unwrap_or_default()
}

/// Points the index's own entry of `relative` at `file`, dropping its conflict stages, or drops
/// every entry of it without `file`.
fn set_entry(index: &mut gix::index::File, relative: &str, file: Option<(ObjectId, Mode, Stat)>) {
    let name: &BStr = relative.into();
    let Some((id, mode, stat)) = file else {
        index.remove_entries(|_, entry, _| entry == name);
        return;
    };
    index.remove_entries(|_, path, entry| path == name && entry.stage() != Stage::Unconflicted);
    match index.entry_mut_by_path_and_stage(name, Stage::Unconflicted) {
        Some(entry) => {
            entry.id = id;
            entry.mode = mode;
            entry.stat = stat;
        }
        None => {
            index.dangerously_push_entry(stat, id, Flags::empty(), mode, name);
            index.sort_entries();
        }
    }
}

/// The commit `HEAD` names, read from its refs alone, `None` before the first commit.
fn head_commit_id(repo: &Repository) -> Result<Option<ObjectId>, ScmError> {
    Ok(repo.head().map_err(read_error)?.id().map(|id| id.detach()))
}

/// The blob and mode of the file at `relative` in `HEAD` of `repo`, `None` when `HEAD` has no
/// such file or no commit yet.
pub(super) fn head_entry(
    repo: &Repository,
    relative: &str,
) -> Result<Option<(ObjectId, Mode)>, ScmError> {
    let Some(head) = head_commit_id(repo)? else {
        return Ok(None);
    };
    commit_entry(repo, head, relative)
}

/// [`head_entry`] in the commit `commit` of `repo`.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
pub(super) fn commit_entry(
    repo: &Repository,
    commit: ObjectId,
    relative: &str,
) -> Result<Option<(ObjectId, Mode)>, ScmError> {
    let commit = repo.find_commit(commit).map_err(read_error)?;
    let mut tree = commit.tree().map_err(read_error)?;
    let Some(entry) = tree
        .peel_to_entry_by_path(Path::new(relative))
        .map_err(read_error)?
    else {
        return Ok(None);
    };
    let mode = match entry.mode().kind() {
        EntryKind::Blob => Mode::FILE,
        EntryKind::BlobExecutable => Mode::FILE_EXECUTABLE,
        EntryKind::Link => Mode::SYMLINK,
        EntryKind::Commit => Mode::COMMIT,
        EntryKind::Tree => return Err(ScmError::FolderInHead(relative.to_owned())),
    };
    Ok(Some((entry.id().detach(), mode)))
}

/// Where `HEAD` of `repo` stands against the ref `reference` names in full: the commits each
/// reaches that the other does not, each count stopping at `cap`. `None` when there is no such
/// ref.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
pub(super) fn diverged_of(
    repo: &Repository,
    reference: &str,
    cap: usize,
) -> Result<Option<Diverged>, ScmError> {
    let Some(mut found) = repo.try_find_reference(reference).map_err(read_error)? else {
        return Ok(None);
    };
    let base = found.peel_to_id().map_err(read_error)?.detach();
    let head = repo.head_id().map_err(read_error)?.detach();
    let count = |from, hidden| -> Result<usize, ScmError> {
        let walk = repo.rev_walk([from]).with_hidden([hidden]).all();
        walk.map_err(read_error)?
            .take(cap)
            .try_fold(0, |count, info| info.map(|_| count + 1))
            .map_err(read_error)
    };
    let (ahead, behind) = match head == base {
        true => (0, 0),
        false => (count(head, base)?, count(base, head)?),
    };
    Ok(Some(Diverged {
        head: head.to_string(),
        base: base.to_string(),
        ahead,
        behind,
    }))
}

/// [`Repo::branch_states`] of `repo`, its comparisons remembered under `lineage`.
fn states_of(mut repo: Repository, lineage: Lineage) -> Result<BranchStates, ScmError> {
    repo.object_cache_size_if_unset(STATES_OBJECT_CACHE);
    let default = default_branch(&repo);
    let remotes: Vec<String> = repo
        .remote_names()
        .into_iter()
        .map(|name| name.to_string())
        .collect();
    let named: Vec<_> = named_refs(&repo)?
        .into_iter()
        .filter(|(reference, _)| matches!(reference.kind, RefKind::Branch | RefKind::Remote))
        .map(|(reference, tip)| {
            let tracked = (reference.kind == RefKind::Branch)
                .then(|| local_name(&reference.name))
                .flatten()
                .and_then(|full| tracking(&repo, full.as_ref()));
            (reference, tip, tracked)
        })
        .collect();
    // The default branch, the local branch of its name, and the branch
    // that one tracks all stand for the same line.
    let copies: HashSet<&str> = default
        .iter()
        .flat_map(|(default, _)| {
            let local = split_remote_branch(default, remotes.iter().map(String::as_str))
                .map_or(default.as_str(), |(_, branch)| branch);
            named
                .iter()
                .filter(move |(reference, _, _)| {
                    reference.kind == RefKind::Branch && reference.name == local
                })
                .flat_map(|(reference, _, tracked)| {
                    [
                        Some(reference.name.as_str()),
                        tracked.as_ref().map(|(name, _)| name.as_str()),
                    ]
                })
                .flatten()
                .chain([default.as_str()])
        })
        .collect();
    let commit_graph = repo.commit_graph_if_enabled().map_err(read_error)?;
    let mut compare = Comparison::new(
        lineage,
        repo.revision_graph(commit_graph.as_ref()),
        COMPARE_BUDGET,
    );
    let mut branches = Vec::with_capacity(named.len());
    for (reference, tip, tracked) in &named {
        let upstream = match tracked {
            Some((name, Some(upstream))) => compare.of(*tip, *upstream)?.map(|apart| Divergence {
                name: name.clone(),
                ahead: apart.left.min(MAX_DIVERGENCE + 1),
                behind: apart.right.min(MAX_DIVERGENCE + 1),
            }),
            _ => None,
        };
        let base = match &default {
            Some((_, into)) if tip != into && !copies.contains(reference.name.as_str()) => {
                compare.of(*tip, *into)?.map(Apart::base)
            }
            _ => None,
        };
        branches.push(BranchState {
            name: reference.name.clone(),
            kind: reference.kind,
            upstream,
            base,
        });
    }
    Ok(BranchStates {
        default: default.map(|(name, id)| RefTarget {
            name,
            target: id.to_string(),
        }),
        branches,
        truncated: false,
    })
}

/// Whether git's config outside any repository sets `key`: the system's,
/// the user's, or the environment's overrides. Config that cannot be read
/// sets nothing.
pub fn configured_globally(key: &str) -> bool {
    [
        ConfigFile::from_globals(),
        ConfigFile::from_environment_overrides(),
    ]
    .iter()
    .flatten()
    .any(|config| config.string(key).is_some())
}

/// Whether `name` can name a new local branch. A name git would read as an
/// option is refused too, so it never reaches a command line as one.
pub fn valid_branch_name(name: &str) -> bool {
    !name.starts_with(OPTION_PREFIX)
        && gix::validate::reference::branch_name(
            format!("{BRANCH_PREFIX}{name}").as_bytes().as_bstr(),
        )
        .is_ok()
}

/// Whether `name` can name a new tag, refusing what reads as an option.
pub fn valid_tag_name(name: &str) -> bool {
    !name.starts_with(OPTION_PREFIX)
        && gix::validate::reference::name(format!("{TAG_PREFIX}{name}").as_bytes().as_bstr())
            .is_ok()
}

/// A stash's reflog line, split into the branch it was made on and what it
/// says. A message `git stash` did not write is kept whole.
fn stash_of(index: usize, line: &gix::refs::log::Line) -> Stash {
    let text = line.message.to_str_lossy();
    let (branch, message) = STASH_PREFIXES
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .and_then(|rest| rest.split_once(STASH_BRANCH_END))
        .map_or_else(
            || (None, text.to_string()),
            |(branch, message)| {
                (
                    (branch != STASH_NO_BRANCH).then(|| branch.to_owned()),
                    message.to_owned(),
                )
            },
        );
    Stash {
        index,
        id: line.new_oid.to_string(),
        message,
        branch,
        committed: line.signature.time.seconds,
    }
}

fn head_label(repo: &Repository) -> Option<String> {
    match repo.head_ref().ok().flatten() {
        Some(reference) => Some(reference.name().shorten().to_string()),
        None => repo
            .head_id()
            .ok()
            .map(|id| id.to_hex_with_len(ID_LENGTH).to_string()),
    }
}

/// Where `repo` reads its objects from, each canonical: the git directory every worktree shares,
/// its own object directory, then every alternate object directory it borrows from.
pub(super) fn object_sources_of(repo: &Repository) -> Result<Vec<PathBuf>, ScmError> {
    let store = repo.objects.store_ref();
    let alternates = store.alternate_db_paths().map_err(read_error)?;
    [repo.common_dir(), store.path()]
        .into_iter()
        .chain(alternates.iter().map(PathBuf::as_path))
        .map(object_source)
        .collect()
}

/// `path` canonical, refused when it is not UTF-8: a permission check names a folder by its text,
/// so a name that text cannot spell exactly could stand for another folder.
fn object_source(path: &Path) -> Result<PathBuf, ScmError> {
    let canonical = path.canonicalize().map_err(read_error)?;
    match canonical.to_str() {
        Some(_) => Ok(canonical),
        None => Err(ScmError::NotUtf8(canonical.display().to_string())),
    }
}

pub(super) fn read_error(error: impl Error + 'static) -> ScmError {
    if workcell_git::is_over_limit(&error) {
        return ScmError::ObjectTooLarge;
    }
    if workcell_git::is_out_of_memory(&error)
        && let Some(limits) = process::confined_to()
    {
        return ScmError::MemoryLimit(limits.memory / MEBIBYTE);
    }
    ScmError::Read(error.to_string())
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn commit_of(repo: &Repository, id: ObjectId) -> Result<Commit, ScmError> {
    let commit = repo.find_commit(id).map_err(read_error)?;
    let message = commit.message().map_err(read_error)?;
    let author = commit.author().ok();
    Ok(Commit {
        id: id.to_string(),
        summary: message.summary().to_str_lossy().into_owned(),
        // The raw remainder rather than `body()`, which parses trailers off the
        // end: a `Signed-off-by` is part of what a reader came to read.
        body: message.body.map(|body| body.to_str_lossy().into_owned()),
        author: author
            .map(|author| author.name.to_str_lossy().into_owned())
            .unwrap_or_default(),
        email: author
            .map(|author| author.email.to_str_lossy().into_owned())
            .unwrap_or_default(),
        committed: author.map(|author| author.seconds()).unwrap_or_default(),
        parents: commit.parent_ids().map(|id| id.to_string()).collect(),
    })
}

fn page_of(
    repo: &Repository,
    topology: &mut Topology,
    offset: usize,
    limit: usize,
) -> Result<HistoryPage, ScmError> {
    let nodes = &topology.nodes;
    let end = offset
        .saturating_add(limit.min(HISTORY_PAGE_LIMIT))
        .min(nodes.len());
    let edge = repo.shallow_commits().map_err(read_error)?;
    let commits = nodes
        .get(offset..end)
        .unwrap_or_default()
        .iter()
        .map(|node| {
            Ok(HistoryCommit {
                commit: shortened(commit_of(repo, node.id)?),
                refs: topology.refs.remove(&node.id).unwrap_or_default(),
                boundary: edge.as_ref().is_some_and(|edge| edge.contains(&node.id)),
                remote_only: topology.remote_only.contains(&node.id),
            })
        })
        .collect::<Result<_, ScmError>>()?;
    Ok(HistoryPage {
        commits,
        next: (end < nodes.len()).then_some(end),
        head: topology.head.map(|id| id.to_string()),
        shallow: edge.is_some(),
    })
}

/// `commit` with its subject, author, email and body cut to what a history page carries, each
/// ending in a marker where it was cut.
fn shortened(mut commit: Commit) -> Commit {
    for line in [&mut commit.summary, &mut commit.author, &mut commit.email] {
        shorten(line, MAX_PAGE_LINE_BYTES, LINE_CUT);
    }
    if let Some(body) = &mut commit.body {
        shorten(body, MAX_PAGE_BODY_BYTES, BODY_CUT);
    }
    commit
}

/// Cuts `text` to at most `max` bytes at a character boundary, `marker` taking the last of them.
pub(in crate::scm) fn shorten(text: &mut String, max: usize, marker: &str) {
    if text.len() > max {
        text.truncate(text.floor_char_boundary(max - marker.len()));
        text.push_str(marker);
    }
}

/// How many of `commits`, from the first, fit `budget` bytes of JSON with the rows `rows` lays
/// out for them, and never fewer than one.
fn fitting(commits: &[HistoryCommit], rows: &[GraphRow], budget: usize) -> usize {
    let mut rows = rows.iter();
    let mut taken: usize = 0;
    for (index, commit) in commits.iter().enumerate() {
        taken = taken.saturating_add(json_bytes(commit));
        for row in rows.by_ref() {
            taken = taken.saturating_add(json_bytes(row));
            if row.id.is_some() {
                break;
            }
        }
        if taken > budget {
            return index.max(1);
        }
    }
    commits.len()
}

/// The bytes `value` takes as JSON.
pub(in crate::scm) fn json_bytes(value: &impl Serialize) -> usize {
    let mut counted = Counted(0);
    serde_json::to_writer(&mut counted, value).map_or(usize::MAX, |()| counted.0)
}

/// A writer that only counts what it is given.
struct Counted(usize);

impl Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The first `end` commits of a walk as the graph lays them out. A parent
/// missing from the repository, as past a shallow clone's edge, is left out,
/// so its lane ends there rather than running on to the bottom.
fn lineage(repo: &Repository, nodes: &[Node], end: usize) -> Vec<(String, Vec<String>)> {
    let walked: HashSet<ObjectId> = nodes.iter().map(|node| node.id).collect();
    nodes
        .iter()
        .take(end)
        .map(|node| {
            let parents = node
                .parents
                .iter()
                .filter(|parent| walked.contains(*parent) || repo.has_object(*parent))
                .map(ObjectId::to_string)
                .collect();
            (node.id.to_string(), parents)
        })
        .collect()
}

/// Walks `source` and orders what it found, and gathers the refs that name
/// commits, the checked-out branch marked as `HEAD`'s.
fn topology(repo: &Repository, source: &HistorySource) -> Result<Topology, ScmError> {
    let head = repo.head_id().ok().map(|id| id.detach());
    let current = repo.head_name().map_err(read_error)?;
    let named = named_refs(repo)?;
    let upstream = current
        .as_ref()
        .and_then(|branch| tracking(repo, branch.as_ref())?.1);
    let tips = match source {
        HistorySource::Auto => head.into_iter().chain(upstream).collect(),
        HistorySource::Local => head.into_iter().chain(local_tips(&named)).collect(),
        HistorySource::Tracked => head
            .into_iter()
            .chain(local_tips(&named))
            .chain(named.iter().filter_map(|(reference, _)| {
                let branch =
                    (reference.kind == RefKind::Branch).then(|| local_name(&reference.name))??;
                tracking(repo, branch.as_ref())?.1
            }))
            .collect(),
        HistorySource::All { hidden_remotes } => {
            let remotes: Vec<String> = repo
                .remote_names()
                .iter()
                .map(|name| name.to_string())
                .collect();
            let hidden = |reference: &Ref| {
                reference.kind == RefKind::Remote
                    && split_remote_branch(&reference.name, remotes.iter().map(String::as_str))
                        .is_some_and(|(remote, _)| {
                            hidden_remotes.iter().any(|hidden| hidden == remote)
                        })
            };
            head.into_iter()
                .chain(
                    named
                        .iter()
                        .filter(|(reference, _)| !hidden(reference))
                        .map(|(_, id)| *id),
                )
                .collect()
        }
        HistorySource::Ref(name) => vec![resolve(repo, name)?],
    };
    let nodes = topological(walk(repo, tips)?);
    let remote_only = remote_only(repo, &nodes, &named, head.into_iter().chain(upstream))?;

    let current = current.map(|name| name.shorten().to_string());
    let mut refs: HashMap<ObjectId, Vec<Ref>> = HashMap::new();
    for (mut reference, id) in named {
        if reference.kind == RefKind::Branch && current.as_deref() == Some(&reference.name) {
            reference.kind = RefKind::Head;
        }
        refs.entry(id).or_default().push(reference);
    }
    if let (None, Some(head)) = (&current, head) {
        refs.entry(head).or_default().push(Ref {
            kind: RefKind::Head,
            name: DETACHED_HEAD.to_owned(),
        });
    }
    for named in refs.values_mut() {
        named.sort();
    }
    Ok(Topology {
        nodes,
        refs,
        head,
        remote_only,
    })
}

/// The commits of `nodes`, children first, that no local branch or tag
/// reaches, nor any of `local`. A local tip the walk left out, as `Auto` and
/// one ref leave out branches, is walked from too, back to the oldest commit
/// still in question.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn remote_only(
    repo: &Repository,
    nodes: &[Node],
    named: &[(Ref, ObjectId)],
    local: impl IntoIterator<Item = ObjectId>,
) -> Result<HashSet<ObjectId>, ScmError> {
    let tips: Vec<ObjectId> = named
        .iter()
        .filter(|(reference, _)| reference.kind != RefKind::Remote)
        .map(|(_, id)| *id)
        .chain(local)
        .collect();
    let mut reached: HashSet<ObjectId> = tips.iter().copied().collect();
    let mut remote_only = HashSet::new();
    for node in nodes {
        if reached.contains(&node.id) {
            reached.extend(node.parents.iter().copied());
        } else {
            remote_only.insert(node.id);
        }
    }
    let walked: HashSet<ObjectId> = nodes.iter().map(|node| node.id).collect();
    let outside: Vec<ObjectId> = tips
        .into_iter()
        .filter(|tip| !walked.contains(tip) && repo.has_object(tip))
        .collect();
    let oldest = nodes
        .iter()
        .filter(|node| remote_only.contains(&node.id))
        .map(|node| node.time)
        .min();
    let Some(oldest) = oldest.filter(|_| !outside.is_empty()) else {
        return Ok(remote_only);
    };
    for info in repo
        .rev_walk(outside)
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .all()
        .map_err(read_error)?
        .take(HISTORY_WALK_LIMIT)
    {
        let info = info.map_err(read_error)?;
        if info.commit_time.unwrap_or_default() < oldest {
            break;
        }
        remote_only.remove(&info.id);
        if remote_only.is_empty() {
            break;
        }
    }
    Ok(remote_only)
}

/// Every local branch, remote-tracking branch and tag with the commit it
/// names. A remote's symbolic `HEAD` only repeats one of its branches, and a
/// ref whose commit is missing, as past a shallow clone's edge, names nothing
/// the history can show.
fn named_refs(repo: &Repository) -> Result<Vec<(Ref, ObjectId)>, ScmError> {
    let platform = repo.references().map_err(read_error)?;
    let mut named = Vec::new();
    for (kind, references) in [
        (RefKind::Branch, platform.local_branches()),
        (RefKind::Remote, platform.remote_branches()),
        (RefKind::Tag, platform.tags()),
    ] {
        for reference in references.map_err(read_error)? {
            let mut reference = reference.map_err(read_error)?;
            if matches!(reference.target(), TargetRef::Symbolic(_)) {
                continue;
            }
            if let Some(id) = peeled_commit(repo, &mut reference) {
                let name = reference.name().shorten().to_string();
                named.push((Ref { kind, name }, id));
            }
        }
    }
    Ok(named)
}

/// Whether `error` says a ref's name is too long for the file a loose ref is stored in, so git
/// reads no ref of that name.
fn too_long_for_a_file(error: &GixError) -> bool {
    error
        .downcast_any_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::InvalidFilename)
}

/// The commit `reference` peels to, `None` where it peels to another kind of object or to
/// nothing this repository holds.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn peeled_commit(repo: &Repository, reference: &mut Reference<'_>) -> Option<ObjectId> {
    match reference.peel_to_id() {
        Ok(id) => Some(id.detach()).filter(|id| is_commit(repo, *id)),
        Err(error) => {
            debug!(reference = %reference.name().shorten(), %error, "skipping a ref that does not peel");
            None
        }
    }
}

fn local_tips(named: &[(Ref, ObjectId)]) -> impl Iterator<Item = ObjectId> {
    named
        .iter()
        .filter(|(reference, _)| reference.kind == RefKind::Branch)
        .map(|(_, id)| *id)
}

/// A remote-tracking branch's short name, such as `origin/topic`, split into
/// the longest of `remotes` it starts with and the branch on that remote.
pub fn split_remote_branch<'name, 'remote>(
    name: &'name str,
    remotes: impl IntoIterator<Item = &'remote str>,
) -> Option<(&'name str, &'name str)> {
    let length = remotes
        .into_iter()
        .filter(|remote| {
            name.strip_prefix(remote)
                .is_some_and(|branch| branch.len() > 1 && branch.starts_with('/'))
        })
        .map(str::len)
        .max()?;
    Some((&name[..length], &name[length + 1..]))
}

/// The branch the line opening at a commit with `refs` takes its colour by:
/// a local branch before a remote-tracking one, which leaves out its remote so
/// `origin/feature` matches `feature`.
pub fn lane_name<'a>(refs: &'a [Ref], remotes: &[String]) -> Option<&'a str> {
    let reference = refs
        .iter()
        .filter(|reference| reference.kind != RefKind::Tag && reference.name != DETACHED_HEAD)
        .min()?;
    Some(match reference.kind {
        RefKind::Remote => split_remote_branch(&reference.name, remotes.iter().map(String::as_str))
            .map_or(reference.name.as_str(), |(_, branch)| branch),
        _ => &reference.name,
    })
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn is_commit(repo: &Repository, id: ObjectId) -> bool {
    repo.find_header(id)
        .is_ok_and(|header| header.kind() == Kind::Commit)
}

/// The branch `HEAD` names, read from `HEAD` alone, which opening the
/// repository checked. `head_name` also reads the branch's own ref, unchecked,
/// to tell whether it is born.
fn head_branch(repo: &Repository) -> Option<FullName> {
    repo.find_reference(HEAD)
        .ok()?
        .target()
        .try_name()
        .map(ToOwned::to_owned)
}

/// The short name of the branch `branch` tracks and the commit it points at,
/// which is `None` when the tracking branch is gone. A branch whose upstream
/// cannot be worked out, such as one naming a remote that was removed, tracks
/// nothing.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn tracking(repo: &Repository, branch: &FullNameRef) -> Option<(String, Option<ObjectId>)> {
    let tracking = match repo.branch_remote_tracking_ref_name(branch, Direction::Fetch)? {
        Ok(tracking) => tracking,
        Err(error) => {
            warn!(branch = %branch.as_bstr(), %error, "cannot work out the upstream");
            return None;
        }
    };
    let tip = repo
        .try_find_reference(tracking.as_ref())
        .ok()
        .flatten()
        .and_then(|mut reference| reference.peel_to_id().ok())
        .map(|id| id.detach());
    Some((tracking.shorten().to_string(), tip))
}

/// The ref a fetch refspec from `source` to `destination` fetched into
/// `tracking`, each side either a full name or one `*` pattern.
fn mirrored(source: &str, destination: &str, tracking: &str) -> Option<String> {
    let Some((before, after)) = destination.split_once(WILDCARD) else {
        return (destination == tracking).then(|| source.to_owned());
    };
    let matched = tracking
        .strip_prefix(before)?
        .strip_suffix(after)
        .filter(|matched| !matched.is_empty())?;
    let (source_before, source_after) = source.split_once(WILDCARD)?;
    Some(format!("{source_before}{matched}{source_after}"))
}

fn local_name(branch: &str) -> Option<FullName> {
    FullName::try_from(format!("{BRANCH_PREFIX}{branch}")).ok()
}

/// The branch others merge into, by short name, and its commit: what the
/// `HEAD` of the remote the checked-out branch tracks names, else that of the
/// default remote, else `init.defaultBranch`, else `main` or `master`, each
/// only when that branch exists.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn default_branch(repo: &Repository) -> Option<(String, ObjectId)> {
    let tracked = repo
        .head_name()
        .ok()
        .flatten()
        .and_then(|branch| repo.branch_remote_name(branch.shorten(), Direction::Fetch))
        .and_then(|name| name.as_symbol().map(str::to_owned));
    let fallback = repo
        .remote_default_name(Direction::Fetch)
        .map(|name| name.to_string());
    let remote_heads = tracked.into_iter().chain(fallback).filter_map(|remote| {
        let head = format!("{REMOTE_PREFIX}{remote}/{REMOTE_HEAD}");
        match repo.try_find_reference(head.as_str()).ok()??.target() {
            TargetRef::Symbolic(target) => Some(target.to_owned()),
            TargetRef::Object(_) => None,
        }
    });
    let configured = repo
        .config_snapshot()
        .string(DEFAULT_BRANCH_KEY)
        .and_then(|name| local_name(&name.to_string()));
    remote_heads
        .chain(configured)
        .chain(DEFAULT_BRANCH_NAMES.into_iter().filter_map(local_name))
        .find_map(|full| {
            let id = repo
                .try_find_reference(full.as_ref())
                .ok()??
                .peel_to_id()
                .ok()?
                .detach();
            is_commit(repo, id).then(|| (full.shorten().to_string(), id))
        })
}

/// What two commits each reach that the other does not, and whether they
/// share any history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct Apart {
    left: usize,
    right: usize,
    shared: bool,
}

impl Apart {
    /// Where the left commit, a branch's tip, stands against the right one,
    /// the default branch's.
    fn base(self) -> BaseState {
        match self {
            Apart { left: 0, .. } => BaseState::Merged,
            Apart {
                shared: true, left, ..
            } => BaseState::Unmerged {
                ahead: left.min(MAX_DIVERGENCE + 1),
            },
            Apart { .. } => BaseState::Orphaned,
        }
    }
}

const LEFT: u8 = 1;
const RIGHT: u8 = 2;
const BOTH: u8 = LEFT | RIGHT;

/// Which of the two commits a comparison reaches a commit from, and which of
/// those it counted the commit for when it last took it off the queue. `round`
/// tells this comparison's marks from an earlier one's.
#[derive(Clone, Copy, Default)]
struct Paint {
    round: u32,
    sides: u8,
    counted: u8,
}

type PaintGraph<'find, 'cache> = Graph<'find, 'cache, GraphNode<Paint>>;
/// A commit's place in a comparison's queue, its generation then its time,
/// the greatest taken first.
type Order = (u32, i64);
type Remembered = HashMap<(Lineage, ObjectId, ObjectId), Option<Apart>>;

/// Comparisons of earlier calls, by the history they were made over and the two commits; `None`
/// for one that ran out of budget.
static REMEMBERED: LazyLock<Mutex<Remembered>> = LazyLock::new(Mutex::default);

/// The history a comparison was made over: the repository's common directory and a hash of where
/// a shallow clone's history ends, 0 for a whole one. Two commits stand apart the same way in any
/// history that ends in the same place, so a deepened clone, or one made again in the same place
/// with another edge, is compared again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Lineage {
    common_dir: PathBuf,
    edge: u64,
}

/// The [`Lineage`] of `repo`, whose common directory is `common_dir`.
fn lineage_of(repo: &Repository, common_dir: PathBuf) -> Result<Lineage, ScmError> {
    let edge = repo
        .shallow_commits()
        .map_err(read_error)?
        .map_or(0, |edge| {
            let mut hasher = DefaultHasher::new();
            edge.hash(&mut hasher);
            hasher.finish()
        });
    Ok(Lineage { common_dir, edge })
}

/// A comparison of two commits, by id, as [`Repo::branch_states`] remembers it, with the edge
/// of the history it was made over.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct KnownApart {
    pub(super) left: String,
    pub(super) right: String,
    pub(super) edge: u64,
    pub(super) apart: Option<Apart>,
}

/// The comparisons remembered of the repository whose common directory is `common_dir`, over
/// any history it had.
pub(super) fn remembered(common_dir: &Path) -> Vec<KnownApart> {
    REMEMBERED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|((lineage, _, _), _)| lineage.common_dir == common_dir)
        .map(|((lineage, left, right), apart)| KnownApart {
            left: left.to_string(),
            right: right.to_string(),
            edge: lineage.edge,
            apart: *apart,
        })
        .collect()
}

/// Remembers `known` as comparisons of the repository whose common directory is `common_dir`,
/// all of them or, when one does not name two commits, none.
pub(super) fn remember(common_dir: &Path, known: Vec<KnownApart>) -> Result<(), ScmError> {
    let id = |hex: &str| ObjectId::from_hex(hex.as_bytes()).map_err(read_error);
    let pairs = known
        .into_iter()
        .map(|pair| {
            let lineage = Lineage {
                common_dir: common_dir.to_owned(),
                edge: pair.edge,
            };
            Ok(((lineage, id(&pair.left)?, id(&pair.right)?), pair.apart))
        })
        .collect::<Result<Vec<_>, ScmError>>()?;
    let mut remembered = REMEMBERED.lock().unwrap_or_else(PoisonError::into_inner);
    if remembered.len().saturating_add(pairs.len()) > MAX_REMEMBERED_COMPARISONS {
        remembered.clear();
    }
    remembered.extend(pairs);
    Ok(())
}

/// Compares pairs of commits over one graph, so each commit is decoded once
/// however many comparisons read it.
struct Comparison<'find, 'cache> {
    lineage: Lineage,
    graph: PaintGraph<'find, 'cache>,
    budget: usize,
    round: u32,
}

impl<'find, 'cache> Comparison<'find, 'cache> {
    fn new(lineage: Lineage, graph: PaintGraph<'find, 'cache>, budget: usize) -> Self {
        Self {
            lineage,
            graph,
            budget,
            round: 0,
        }
    }

    /// How `left` and `right` stand apart, remembered across calls. `None`
    /// when telling that takes more than the budget.
    fn of(&mut self, left: ObjectId, right: ObjectId) -> Result<Option<Apart>, ScmError> {
        let key = (self.lineage.clone(), left, right);
        if let Some(known) = REMEMBERED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Ok(*known);
        }
        let apart = self.walk(left, right)?;
        let mut remembered = REMEMBERED.lock().unwrap_or_else(PoisonError::into_inner);
        if remembered.len() >= MAX_REMEMBERED_COMPARISONS {
            remembered.clear();
        }
        remembered.insert(key, apart);
        Ok(apart)
    }

    /// Paints down from both commits, the newest first, until every commit
    /// still queued is reached from both, as `git rev-list --left-right
    /// --count` does. A commit that a side reaches after it was counted,
    /// which clock skew or equal commit times can cause, is counted again at
    /// once, and so are the counted commits under it. Of commits equally
    /// new, the first queued is taken first, which reads children before
    /// their parents.
    fn walk(&mut self, left: ObjectId, right: ObjectId) -> Result<Option<Apart>, ScmError> {
        if left == right {
            return Ok(Some(Apart {
                left: 0,
                right: 0,
                shared: true,
            }));
        }
        self.round += 1;
        let mut apart = Apart {
            left: 0,
            right: 0,
            shared: false,
        };
        let mut queue = BinaryHeap::new();
        let mut queued = 0_usize;
        let mut spread = vec![(left, LEFT), (right, RIGHT)];
        let mut read = 0;
        loop {
            while let Some((id, sides)) = spread.pop() {
                let Some((order, counted)) = self.paint(id, sides)? else {
                    continue;
                };
                if counted == 0 {
                    queued += 1;
                    queue.push((order, Reverse(queued), id));
                    continue;
                }
                read += 1;
                if read > self.budget {
                    return Ok(None);
                }
                spread.extend(self.count(id, &mut apart));
            }
            if !queue.is_empty() && queue.iter().all(|(_, _, id)| self.sides(id) == BOTH) {
                apart.shared = true;
                break;
            }
            let Some((_, _, id)) = queue.pop() else {
                break;
            };
            if self.sides(&id) == self.graph.get(&id).map_or(0, |commit| commit.data.counted) {
                continue;
            }
            read += 1;
            if read > self.budget {
                return Ok(None);
            }
            spread.extend(self.count(id, &mut apart));
        }
        Ok(Some(apart))
    }

    /// Counts `id` for the sides that reach it now instead of those it was
    /// counted for, and gives its parents with those sides to paint.
    fn count(&mut self, id: ObjectId, apart: &mut Apart) -> Vec<(ObjectId, u8)> {
        let Some(commit) = self.graph.get_mut(&id) else {
            return Vec::new();
        };
        let Paint { sides, counted, .. } = commit.data;
        commit.data.counted = sides;
        for (side, count) in [(LEFT, &mut apart.left), (RIGHT, &mut apart.right)] {
            *count = *count + usize::from(sides == side) - usize::from(counted == side);
        }
        apart.shared |= sides == BOTH;
        commit
            .parents
            .iter()
            .map(|parent| (*parent, sides))
            .collect()
    }

    /// Marks `id` as reached from `sides`, and gives its place in the queue
    /// and what it was counted for when that adds a side. A commit missing
    /// past a shallow clone's edge is skipped.
    fn paint(&mut self, id: ObjectId, sides: u8) -> Result<Option<(Order, u8)>, ScmError> {
        let round = self.round;
        let mut added = false;
        let commit = self
            .graph
            .get_or_insert_commit(id, |paint| {
                if paint.round != round {
                    *paint = Paint {
                        round,
                        ..Paint::default()
                    };
                }
                added = paint.sides | sides != paint.sides;
                paint.sides |= sides;
            })
            .map_err(read_error)?;
        Ok(commit.filter(|_| added).map(|commit| {
            (
                (commit.generation.unwrap_or(u32::MAX), commit.commit_time),
                commit.data.counted,
            )
        }))
    }

    fn sides(&self, id: &ObjectId) -> u8 {
        self.graph
            .get(id)
            .filter(|commit| commit.data.round == self.round)
            .map_or(0, |commit| commit.data.sides)
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn resolve(repo: &Repository, name: &str) -> Result<ObjectId, ScmError> {
    let mut reference = repo
        .try_find_reference(name)
        .map_err(|_| ScmError::UnknownRef(name.to_owned()))?
        .ok_or_else(|| ScmError::UnknownRef(name.to_owned()))?;
    Ok(reference.peel_to_id().map_err(read_error)?.detach())
}

/// The commits reachable from `tips`, newest commit first, up to
/// [`HISTORY_WALK_LIMIT`]. The walk honours a shallow clone's edge, so its
/// missing parents end the history rather than failing it.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn walk(repo: &Repository, tips: Vec<ObjectId>) -> Result<Vec<Node>, ScmError> {
    let tips: Vec<ObjectId> = tips.into_iter().filter(|id| repo.has_object(id)).collect();
    if tips.is_empty() {
        return Ok(Vec::new());
    }
    repo.rev_walk(tips)
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .all()
        .map_err(read_error)?
        .take(HISTORY_WALK_LIMIT)
        .map(|info| {
            let info = info.map_err(read_error)?;
            Ok(Node {
                id: info.id,
                time: info.commit_time.unwrap_or_default(),
                parents: info.parent_ids,
            })
        })
        .collect()
}

/// Orders `nodes` so every commit comes before its parents, taking the newest
/// commit among those whose children have all been placed. Parents outside
/// the walk impose nothing.
fn topological(nodes: Vec<Node>) -> Vec<Node> {
    let index: HashMap<ObjectId, usize> = nodes
        .iter()
        .enumerate()
        .map(|(position, node)| (node.id, position))
        .collect();
    let mut children = vec![0_usize; nodes.len()];
    for parent in nodes.iter().flat_map(|node| node.parents.iter()) {
        if let Some(&position) = index.get(parent) {
            children[position] += 1;
        }
    }
    let mut ready: BinaryHeap<(i64, Reverse<usize>)> = children
        .iter()
        .enumerate()
        .filter(|(_, count)| **count == 0)
        .map(|(position, _)| (nodes[position].time, Reverse(position)))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some((_, Reverse(position))) = ready.pop() {
        order.push(position);
        for parent in &nodes[position].parents {
            if let Some(&parent) = index.get(parent) {
                children[parent] -= 1;
                if children[parent] == 0 {
                    ready.push((nodes[parent].time, Reverse(parent)));
                }
            }
        }
    }
    let mut slots: Vec<Option<Node>> = nodes.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|position| slots[position].take())
        .collect()
}

/// How many commits `from` reaches that `hidden` does not.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn count_hiding(repo: &Repository, from: ObjectId, hidden: ObjectId) -> Result<usize, ScmError> {
    repo.rev_walk([from])
        .with_hidden([hidden])
        .all()
        .map_err(read_error)?
        .try_fold(0, |count, info| info.map(|_| count + 1))
        .map_err(read_error)
}

/// What changed from `old` to `new`, renames tracked: the first
/// [`COMMIT_DIFF_FILES`] paths in path order, each with its line counts.
///
/// Telling an edited move from an unrelated addition diffs every added file
/// against every deleted one, which takes many seconds over 2,000 additions
/// and 100 deletions. A change too big to list whole finds only unedited moves.
fn tree_files(
    repo: &Repository,
    old: &gix::Tree<'_>,
    new: &gix::Tree<'_>,
) -> Result<CommitFiles, ScmError> {
    let renames = if changed_blobs(old, new, None)?.len() > COMMIT_DIFF_FILES {
        Rewrites {
            percentage: None,
            ..Rewrites::default()
        }
    } else {
        Rewrites::default()
    };
    let mut changes = changed_blobs(old, new, Some(renames))?;
    changes.sort_by(|(a, _), (b, _)| a.relative.cmp(&b.relative));
    let total = changes.len();
    changes.truncate(COMMIT_DIFF_FILES);
    let mut cache = repo
        .diff_resource_cache_for_tree_diff()
        .map_err(read_error)?;
    let files = changes
        .into_iter()
        .map(|(path, change)| {
            let stats = line_stats(&change.attach(repo, repo), &mut cache).map_err(read_error)?;
            Ok(CommitPath { stats, ..path })
        })
        .collect::<Result<Vec<_>, ScmError>>()?;

    Ok(CommitFiles {
        truncated: total > files.len(),
        files,
        total,
    })
}

/// Every file and symlink that differs from `old` to `new`, with `renames`
/// tracked, and the change that reads its sides.
fn changed_blobs(
    old: &gix::Tree<'_>,
    new: &gix::Tree<'_>,
    renames: Option<Rewrites>,
) -> Result<Vec<(CommitPath, ChangeDetached)>, ScmError> {
    let mut changes = Vec::new();
    old.changes()
        .map_err(read_error)?
        .options(|options| {
            options.track_rewrites(renames);
        })
        .for_each_to_obtain_tree(new, |change| {
            let relative = change.location().to_str_lossy().into_owned();
            let (mark, from) = match change {
                TreeChange::Addition { entry_mode, .. } if entry_mode.is_blob_or_symlink() => {
                    (GitMark::Added, None)
                }
                TreeChange::Deletion { entry_mode, .. } if entry_mode.is_blob_or_symlink() => {
                    (GitMark::Deleted, None)
                }
                TreeChange::Modification { entry_mode, .. } if entry_mode.is_blob_or_symlink() => {
                    (GitMark::Modified, None)
                }
                TreeChange::Rewrite {
                    source_location,
                    entry_mode,
                    copy: false,
                    ..
                } if entry_mode.is_blob_or_symlink() => (
                    GitMark::Renamed,
                    Some(source_location.to_str_lossy().into_owned()),
                ),
                _ => return Ok(Action::Continue(())),
            };
            let path = CommitPath {
                relative,
                from,
                mark,
                stats: None,
            };
            changes.push((path, change.detach()));
            Ok(Action::Continue(()))
        })
        .map_err(read_error)?;
    Ok(changes)
}

fn line_stats(
    change: &TreeChange<'_, '_, '_>,
    cache: &mut DiffCache,
) -> gix::Result<Option<LineStats>> {
    let counts = change.diff(cache)?.line_counts()?;
    cache.clear_resource_cache_keep_allocation();
    Ok(counts.map(|counts| LineStats {
        additions: counts.insertions,
        deletions: counts.removals,
    }))
}

/// Whether the index holds `path` only as the stages of an unresolved merge.
fn is_conflicted(repo: &Repository, path: &BStr) -> Result<bool, ScmError> {
    let index = repo.index_or_empty().map_err(read_error)?;
    Ok(index.entry_range(path).is_some_and(|range| {
        index.entries()[range]
            .iter()
            .any(|entry| entry.stage() != Stage::Unconflicted)
    }))
}

/// The file or link at `relative` in `tree`, `None` where a folder or a
/// submodule stands there instead, as one does where a file turned into one.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn entry_id(tree: &mut gix::Tree<'_>, relative: &str) -> Result<Option<ObjectId>, ScmError> {
    let entry = tree
        .peel_to_entry_by_path(Path::new(relative))
        .map_err(read_error)?;
    Ok(entry
        .filter(|entry| entry.mode().is_blob_or_symlink())
        .map(|entry| entry.id().detach()))
}

#[cfg(test)]
/// A side of a change, which is empty where the path did not exist yet or does
/// not exist any more.
fn blob_text(repo: &Repository, id: Option<ObjectId>) -> Result<String, ScmError> {
    match id {
        Some(id) => text_of(repo, id),
        None => Ok(String::new()),
    }
}

/// Refuses `relative` when it is a separate repository inside `workdir`.
fn nested_repository(workdir: &Path, relative: &str) -> Result<(), ScmError> {
    let path = workdir.join(relative);
    let repository = fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir())
        && fs::symlink_metadata(path.join(".git")).is_ok();
    match repository {
        true => Err(ScmError::NestedRepository(relative.to_owned())),
        false => Ok(()),
    }
}

fn optional_blob(repo: &Repository, id: Option<ObjectId>) -> Result<Option<Vec<u8>>, ScmError> {
    id.map(|id| bounded_blob(repo, id)).transpose()
}

pub(super) fn bounded_blob(repo: &Repository, id: ObjectId) -> Result<Vec<u8>, ScmError> {
    blob_within(repo, id, MAX_FILE_BYTES)
}

/// The most bytes a version of the file at `relative` may hold to be read from git:
/// [`MAX_GRAPH_BYTES`] for a `.cgraph` graph, else [`MAX_FILE_BYTES`].
pub(super) fn blob_limit(relative: &str) -> u64 {
    let graph = Path::new(relative)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(GRAPH_EXTENSION));
    if graph {
        MAX_GRAPH_BYTES
    } else {
        MAX_FILE_BYTES
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
pub(super) fn blob_within(
    repo: &Repository,
    id: ObjectId,
    limit: u64,
) -> Result<Vec<u8>, ScmError> {
    let header = checked_header(repo, id)?;
    if header.size() > limit {
        return Err(ScmError::TooLarge);
    }
    let blob = repo.find_blob(id).map_err(read_error)?;
    Ok(blob.data.to_vec())
}

/// The header of `id`, refused when rebuilding the object takes more than
/// [`MAX_DELTA_CHAIN`] deltas.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn checked_header(repo: &Repository, id: ObjectId) -> Result<Header, ScmError> {
    let header = repo.find_header(id).map_err(read_error)?;
    match workcell_git::chain_too_long(&header) {
        true => Err(ScmError::DeltaChainTooLong),
        false => Ok(header),
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "test-only: reads the blob a test checks"
)]
fn text_of(repo: &Repository, id: gix::ObjectId) -> Result<String, ScmError> {
    let object = repo.find_object(id).map_err(read_error)?;
    Ok(String::from_utf8_lossy(&object.data).into_owned())
}

fn write_error(error: impl Display) -> ScmError {
    ScmError::Write(error.to_string())
}

/// [`ScmError::Changed`] for a file of `root` a write found changed, else [`ScmError::Write`].
fn file_error(root: &Root, error: confined::Error) -> ScmError {
    match error {
        confined::Error::Save(SaveError::Stale(path)) => ScmError::Changed(
            path.strip_prefix(root.path())
                .unwrap_or(&path)
                .display()
                .to_string(),
        ),
        error => write_error(error),
    }
}

fn file_mode(metadata: &fs::Metadata) -> Mode {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.file_type().is_symlink() {
            return Mode::SYMLINK;
        }
        if metadata.permissions().mode() & 0o111 != 0 {
            return Mode::FILE_EXECUTABLE;
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;
    Mode::FILE
}

/// How the index differs from `HEAD` at one path, and where a rename moved it
/// from.
fn staged_mark(change: &gix::diff::index::Change) -> (GitMark, Option<&BStr>) {
    match change {
        gix::diff::index::Change::Addition { .. }
        | gix::diff::index::Change::Rewrite { copy: true, .. } => (GitMark::Added, None),
        gix::diff::index::Change::Deletion { .. } => (GitMark::Deleted, None),
        gix::diff::index::Change::Modification { .. } => (GitMark::Modified, None),
        gix::diff::index::Change::Rewrite {
            source_location, ..
        } => (GitMark::Renamed, Some(source_location.as_ref())),
    }
}

/// Each untracked file on its own, as `git status -uall` lists them: a folder
/// collapsed into one entry is a path no file read accepts.
/// `status.showUntrackedFiles=no` still hides them.
fn untracked_files(repo: &Repository) -> UntrackedFiles {
    match repo
        .config_snapshot()
        .string(Status::SHOW_UNTRACKED_FILES)
        .map(|value| Status::SHOW_UNTRACKED_FILES.try_into_show_untracked_files(value))
    {
        Some(Ok(UntrackedFiles::None)) => UntrackedFiles::None,
        _ => UntrackedFiles::Files,
    }
}

fn is_repository(item: &WorktreeItem) -> bool {
    match item {
        WorktreeItem::DirectoryContents { entry, .. } => {
            entry.disk_kind == Some(DiskKind::Repository)
        }
        WorktreeItem::Modification { entry, .. } => entry.mode.is_submodule(),
        WorktreeItem::Rewrite { .. } => false,
    }
}

/// How the worktree differs from the index at one path, and where a rename
/// moved it from. A file moved on disk is a rename from the index entry it
/// left behind to the untracked file it became.
fn worktree_mark(item: &WorktreeItem) -> Option<(GitMark, Option<&BStr>)> {
    use gix::status::index_worktree::iter::Summary;

    let from = match item {
        WorktreeItem::Rewrite {
            source,
            copy: false,
            ..
        } => Some(source.rela_path()),
        _ => None,
    };
    let mark = match item.summary()? {
        Summary::Removed => GitMark::Deleted,
        Summary::Added | Summary::Copied => GitMark::Untracked,
        Summary::Conflict => GitMark::Conflicted,
        Summary::Renamed => GitMark::Renamed,
        Summary::Modified | Summary::TypeChange | Summary::IntentToAdd => GitMark::Modified,
    };
    Some((mark, from))
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "tests build and read the repositories they check in process"
)]
mod tests {
    use super::{
        Apart, BODY_CUT, BaseState, BranchState, COMMIT_DIFF_FILES, COMPARE_BUDGET, Comparison,
        ConflictKind, DETACHED_HEAD, GitMark, HEAD, HistorySource, ID_LENGTH, KnownApart, LINE_CUT,
        LineStats, MAX_FILE_BYTES, MAX_GRAPH_PAGE_BYTES, MAX_PAGE_BODY_BYTES, MAX_PAGE_LINE_BYTES,
        MAX_REMEMBERED_COMPARISONS, MAX_REVISION_BYTES, MEANWHILE, NamedRef, Ref, RefKind,
        RefTarget, Repo, ScmError, TAG_PREFIX, Upstream, fitting, json_bytes, lane_name,
        lineage_of, mirrored, remember, remembered, shorten, split_remote_branch,
    };
    use crate::scm::engine::{Engine, MAX_LISTED_REFS};
    use crate::scm::graph::RowKind;
    use gix::bstr::BString;
    use gix::zlib::Compression;
    use gix::zlib::stream::deflate;
    use std::collections::HashMap;
    use std::fs;
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::thread;
    use std::time::Duration;
    use tempfile::TempDir;
    use test_case::test_case;

    /// A loose blob whose header claims far more than the limit and whose body is missing, so
    /// reading it whole fails while its header still reads.
    const UNREADABLE_BLOB: &str = "0123456789abcdef0123456789abcdef01234567";
    const NOT_LISTED: &str = "the change the test made is not in the status";
    const REMEMBERING: &str = "remembering";
    /// Where a shallow history ends, as a [`KnownApart`] names it.
    const SHALLOW_EDGE: u64 = 1;
    const ADDED_FILE: &str = "added.txt";
    const MOVED_FROM: &str = "original.txt";
    const MOVED_TO: &str = "a-moved.txt";
    const WRONG_SIDE: &str = "the change is filed under the wrong heading";
    const TEST_AUTHOR: &str = "Workbench Test";
    const TEST_EMAIL: &str = "test@example.invalid";
    const TEST_TIME: &str = "1700000000 +0000";
    const TEST_SECONDS: i64 = 1_700_000_000;
    const NO_PARENT: &str = "the commit does not name the parents it was built on";
    const NO_MESSAGE: &str = "the commit does not say what its message says";
    const SUBJECT: &str = "rewrite the scheduler";
    const BODY: &str = "The old one woke every tick.\nThis one sleeps until there is work.";
    const TRAILER: &str = "Signed-off-by: Ada <ada@example.invalid>";
    /// Comfortably past the 72 characters the log used to clip a subject at.
    const LONG_SUBJECT: usize = 120;
    const NOT_OURS: &str = "a conflicted file must be read against our side, not as all new";
    const WRONG_STAGES: &str = "a conflict must read back the stages the merge recorded";
    const FEATURE: &str = "feature";
    const FEATURE_REF: &str = "refs/heads/feature";
    const BASE_TEXT: &str = "one\ntwo\n";
    const OURS_TEXT: &str = "one\nours\n";
    const THEIRS_TEXT: &str = "one\ntheirs\n";
    const MARKED_TEXT: &str = "one\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature\n";
    #[cfg(unix)]
    const EXECUTABLE_MODE: u32 = 0o755;
    const ALL_STAGES: [Option<&str>; 3] = [Some(BASE_TEXT), Some(OURS_TEXT), Some(THEIRS_TEXT)];
    const OUT_OF_ORDER: &str = "the history is not in the order expected";
    const WRONG_EDGE: &str = "the history does not mark the shallow clone's edge";
    const WRONG_REFS: &str = "the commit does not carry the refs that point at it";
    const NOT_FETCHED: &str = "the last fetch is not the one recorded";
    const WRONG_UPSTREAM: &str = "the upstream does not describe how the branches diverged";
    const WRONG_STATS: &str = "the line counts do not match what the commit changed";
    const MAIN: &str = "main";
    const SUBMODULE: &str = "sub";
    const GITLINK_COMMITTED: &str = "160000,1111111111111111111111111111111111111111,sub";
    const GITLINK_STAGED: &str = "160000,2222222222222222222222222222222222222222,sub";
    #[cfg(unix)]
    const LINK: &str = "link";
    #[cfg(unix)]
    const LINK_COMMITTED: &str = "first-target";
    #[cfg(unix)]
    const LINK_STAGED: &str = "second-target";
    const FOLDER: &str = "folder";
    const SIDE: &str = "side";
    /// A loose branch whose file holds no ref.
    const UNREADABLE_REF: &str = "refs/heads/unreadable";
    const PACKED_REFS: &str = "packed-refs";
    /// A directory of the git directory where gix looks for a ref of a short name it does not
    /// find under `refs/`, the name joined to it.
    const MISSED_LOOKUP: &str = "tags";
    /// Past the 255 bytes Linux and macOS allow a file name.
    const LONGER_THAN_A_FILE_NAME: usize = 300;
    const ORIGIN: &str = "origin";
    const CLONE: &str = "clone";
    const ORIGIN_MAIN: &str = "origin/main";
    const MIRROR: &str = "mirror";
    const FORK: &str = "fork";
    /// A remote whose name starts with another's.
    const NESTED_REMOTE: &str = "origin/fork";
    const LOCAL: &str = "local";
    const ORIGIN_PAGE: &str = "https://origin.example.com/team/repo/commit/";
    const MIRROR_PAGE: &str = "https://mirror.example.com/team/repo/commit/";
    const FORK_PAGE: &str = "https://fork.example.com/team/repo/commit/";
    const WRONG_REMOTE: &str = "the commit links to the wrong remote's code host";
    const WRONG_DEFAULT: &str = "the default branch is not the one git would merge into";
    const WRONG_BASE: &str = "the branch's standing against the default branch is wrong";
    const WRONG_APART: &str = "the comparison does not count what each side alone reaches";
    const TRUNK: &str = "trunk";
    const MASTER: &str = "master";
    const SCRATCH: &str = "scratch";
    const TOPIC: &str = "topic";
    const MERGED: &str = "merged";
    const ORPHAN: &str = "orphan";
    const FRESH: &str = "fresh";
    const GONE: &str = "gone";
    const TRACKER: &str = "tracker";
    const MERGED_VARIANTS: usize = 16;
    /// Read as an absent file, which keeps the developer's own git settings,
    /// such as commit signing, out of the fixtures.
    const NO_GLOBAL_CONFIG: &str = "no-global-gitconfig";
    const PAGE: usize = 50;
    const STASHED: &str = "stashed.txt";
    const TRACKED: &str = "tracked.txt";
    const STASH_MESSAGE: &str = "halfway through";
    const WRONG_STASH: &str = "the stash does not list what was stashed, newest first";
    const WRONG_NAME: &str = "the name is not judged the way git judges it";
    const NOT_RENAMED: &str = "a moved file must be listed once, as a rename from its old path";
    const RENAME_SOURCE: &str = "before.txt";
    const RENAME_TARGET: &str = "after.txt";
    const BEFORE_RENAME: &str = "alpha\nbeta\ngamma\ndelta\nepsilon\n";
    const AFTER_RENAME: &str = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\n";
    const EDITED_TEXT: &str = "one\nchanged\n";
    const INDEX_LOCK: &str = ".git/index.lock";
    /// How long the other process holds the lock: a tenth of
    /// `INDEX_LOCK_WAIT`, so the write only succeeds if it waited.
    const LOCK_HELD_FOR: Duration = Duration::from_millis(100);
    const LOCK_NOT_AWAITED: &str = "staging must wait for a lock another process releases";
    const LOCK_STOLEN: &str = "a lock held past the wait must fail the write and stay in place";
    const UNTRACKED_FILE: &str = "newdir/a.txt";
    const UNTRACKED_NESTED: &str = "newdir/sub/b.txt";
    const NOT_EACH_FILE: &str = "an untracked folder must list each file in it, not the folder";
    const NESTED_REPOSITORY: &str = "nested";
    const NESTED_INSIDE: &str = "nested/inside.txt";
    const NOT_ONE_ENTRY: &str = "a nested repository must be one entry marked as a repository";
    const NOT_REFUSED: &str = "a nested repository must be refused, not read, staged or deleted";
    const RUINED_TEXT: &str = "ruined\n";
    const SAVED_AGAIN: &str = "saved again once the discard was confirmed\n";
    const SEEN_IGNORED: &str =
        "a discard must refuse, and keep, a path that moved since the status it was confirmed on";

    /// A repository with one committed file, so both `HEAD` and the index have
    /// something to say.
    fn repository() -> (TempDir, Repo) {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        fs::write(tmp.path().join("tracked.txt"), "one\ntwo\n").unwrap();

        let workbench = Repo::discover(tmp.path()).unwrap();
        workbench.stage("tracked.txt").unwrap();
        commit(tmp.path(), "initial");
        (tmp, workbench)
    }

    /// Writes the index out as a tree and commits it. The test repositories are
    /// flat, so a single level of entries is all this has to cover. The handle
    /// is opened here rather than passed in, for the reason [`Repo::open`]
    /// gives: a handle that staged before the index file's mtime moved on
    /// answers `index()` from the snapshot it took beforehand.
    fn commit(workdir: &Path, message: &str) {
        commit_to(workdir, "HEAD", message);
    }

    /// The bytes of `relative` at `revision`, read by the engine from the repository it found.
    fn at_revision(
        repo: &Repo,
        revision: &str,
        relative: &str,
    ) -> Result<Option<Vec<u8>>, ScmError> {
        let engine = Engine::current();
        let located = engine.locate(repo.workdir(), &|| false)?;
        engine.revision_bytes(&located, revision, relative, &|| false)
    }

    fn commit_to(workdir: &Path, reference: &str, message: &str) {
        let repo = gix::open(workdir).unwrap();
        let index = repo.index_or_empty().unwrap();
        let mut tree = gix::objs::Tree::empty();
        for entry in index.entries() {
            tree.entries.push(gix::objs::tree::Entry {
                mode: entry.mode.to_tree_entry_mode().unwrap(),
                filename: entry.path(&index).to_owned(),
                oid: entry.id,
            });
        }
        tree.entries.sort();
        let id = repo.write_object(&tree).unwrap();
        // The test environment has no git identity, and inheriting the
        // developer's would make the log assertions depend on it.
        let who = gix::actor::SignatureRef {
            name: TEST_AUTHOR.into(),
            email: TEST_EMAIL.into(),
            time: TEST_TIME,
        };
        repo.commit_as(who, who, reference, message, id, repo.head_id().ok())
            .unwrap();
    }

    /// The repository part way through merging `feature` into `HEAD`, both
    /// having rewritten the line [`repository`] committed second, stopped on
    /// `tracked.txt` with `stages` in the index and the markers on disk.
    fn merging(stages: [Option<&str>; 3]) -> (TempDir, Repo) {
        let (tmp, repo) = repository();
        let tracked = tmp.path().join("tracked.txt");
        fs::write(&tracked, THEIRS_TEXT).unwrap();
        repo.stage("tracked.txt").unwrap();
        commit_to(tmp.path(), FEATURE_REF, "theirs");
        fs::write(&tracked, OURS_TEXT).unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), "ours");

        let feature = gix::open(tmp.path())
            .unwrap()
            .find_reference(FEATURE_REF)
            .unwrap()
            .id()
            .detach();
        fs::write(tmp.path().join(".git/MERGE_HEAD"), format!("{feature}\n")).unwrap();
        repo.record_conflict("tracked.txt", stages).unwrap();
        fs::write(&tracked, MARKED_TEXT).unwrap();
        (tmp, repo)
    }

    #[test]
    fn a_conflicted_path_is_listed_as_a_conflict() {
        let (_tmp, repo) = merging(ALL_STAGES);
        assert_eq!(
            marks(&repo),
            vec![("tracked.txt".to_owned(), false, GitMark::Conflicted)],
            "{NOT_LISTED}"
        );
    }

    #[test]
    fn a_conflicted_worktree_change_is_read_against_head() {
        let (_tmp, repo) = merging(ALL_STAGES);

        let (old, new) = repo.sides("tracked.txt", None, false).unwrap();

        assert_eq!(old, OURS_TEXT, "{NOT_OURS}");
        assert_eq!(new, MARKED_TEXT, "{WRONG_SIDE}");
    }

    #[test_case(ALL_STAGES, ConflictKind::Text ; "both modified")]
    #[test_case([None, Some(OURS_TEXT), Some(THEIRS_TEXT)], ConflictKind::AddedByBoth ; "both added")]
    #[test_case([Some(BASE_TEXT), Some(OURS_TEXT), None], ConflictKind::DeletedByThem ; "deleted by them")]
    #[test_case([Some(BASE_TEXT), None, Some(THEIRS_TEXT)], ConflictKind::DeletedByUs ; "deleted by us")]
    fn a_conflict_reads_each_stage_git_recorded(stages: [Option<&str>; 3], kind: ConflictKind) {
        let (_tmp, repo) = merging(stages);
        let sides = repo
            .conflict_sides("tracked.txt")
            .unwrap()
            .expect(WRONG_STAGES);

        assert_eq!(
            (sides.kind, [sides.base, sides.current, sides.incoming]),
            (kind, stages.map(|text| text.map(str::to_owned))),
            "{WRONG_STAGES}"
        );
        assert_eq!(
            (sides.labels.current, sides.labels.incoming),
            (repo.head_label(), Some(FEATURE.to_owned())),
            "{WRONG_STAGES}"
        );
    }

    #[test]
    fn an_unconflicted_path_has_no_stages() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), OURS_TEXT).unwrap();
        assert_eq!(
            repo.conflict_sides("tracked.txt").unwrap(),
            None,
            "{WRONG_STAGES}"
        );
    }

    fn marks(repo: &Repo) -> Vec<(String, bool, GitMark)> {
        repo.status()
            .unwrap()
            .into_iter()
            .map(|change| (change.relative, change.staged, change.mark))
            .collect()
    }

    #[test]
    fn a_clean_repository_reports_nothing() {
        let (_tmp, repo) = repository();
        assert!(marks(&repo).is_empty(), "{NOT_LISTED}");
    }

    #[test]
    fn a_corrupt_index_is_a_read_error_not_a_clean_status() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(".git/index"), b"invalid index").unwrap();
        assert!(matches!(repo.status(), Err(ScmError::Read(_))));
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_for_alternates_is_a_read_error_rather_than_a_hang() {
        let tmp = TempDir::new().unwrap();
        gix::init(tmp.path()).unwrap();
        let alternates = tmp.path().join(".git/objects/info/alternates");
        fs::create_dir_all(alternates.parent().unwrap()).unwrap();
        fifo(&alternates);
        let expected = workcell_git::OpenError::NotRegularFile(alternates).to_string();

        let error = Repo::discover(tmp.path()).err();

        assert!(
            matches!(&error, Some(ScmError::Read(message)) if *message == expected),
            "{error:?}"
        );
    }

    #[test]
    fn an_untracked_file_is_listed_unstaged_then_staged() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("new.txt"), "hello\n").unwrap();

        assert_eq!(
            marks(&repo),
            vec![("new.txt".to_owned(), false, GitMark::Untracked)],
            "{NOT_LISTED}"
        );

        repo.stage("new.txt").unwrap();

        assert_eq!(
            marks(&repo),
            vec![("new.txt".to_owned(), true, GitMark::Added)],
            "{WRONG_SIDE}"
        );
    }

    #[test]
    fn a_nested_repository_is_one_entry() {
        let (tmp, repo) = nested_repository();

        let listed: Vec<_> = repo
            .status()
            .unwrap()
            .into_iter()
            .map(|change| (change.relative, change.mark, change.repository))
            .collect();
        assert_eq!(
            listed,
            [(NESTED_REPOSITORY.to_owned(), GitMark::Untracked, true)],
            "{NOT_ONE_ENTRY}"
        );
        assert!(tmp.path().join(NESTED_INSIDE).exists());
    }

    #[test_case(|repo| repo.sides(NESTED_REPOSITORY, None, false).map(drop) ; "read")]
    #[test_case(|repo| repo.stage(NESTED_REPOSITORY) ; "staged")]
    #[test_case(|repo| discard_now(repo, &[NESTED_REPOSITORY]) ; "discarded")]
    fn a_nested_repository_is_refused_when(action: fn(&Repo) -> Result<(), ScmError>) {
        let (tmp, repo) = nested_repository();

        assert!(
            matches!(action(&repo), Err(ScmError::NestedRepository(path)) if path == NESTED_REPOSITORY),
            "{NOT_REFUSED}"
        );
        assert!(tmp.path().join(NESTED_INSIDE).exists(), "{NOT_REFUSED}");
        assert!(
            tmp.path().join(NESTED_REPOSITORY).join(".git").exists(),
            "{NOT_REFUSED}"
        );
        assert!(
            marks(&repo).iter().all(|(_, staged, _)| !staged),
            "{NOT_REFUSED}"
        );
    }

    fn nested_repository() -> (TempDir, Repo) {
        let (tmp, repo) = repository();
        gix::init(tmp.path().join(NESTED_REPOSITORY)).unwrap();
        fs::write(tmp.path().join(NESTED_INSIDE), BASE_TEXT).unwrap();
        (tmp, repo)
    }

    #[test_case(None, &[UNTRACKED_FILE, UNTRACKED_NESTED] ; "by_default")]
    #[test_case(Some("normal"), &[UNTRACKED_FILE, UNTRACKED_NESTED] ; "when_git_would_collapse_the_folder")]
    #[test_case(Some("all"), &[UNTRACKED_FILE, UNTRACKED_NESTED] ; "when_git_lists_every_file")]
    #[test_case(Some("no"), &[] ; "unless_untracked_files_are_hidden")]
    fn an_untracked_folder_lists_each_file(show: Option<&str>, listed: &[&str]) {
        let (tmp, repo) = repository();
        if let Some(show) = show {
            git(tmp.path(), &["config", "status.showUntrackedFiles", show]);
        }
        fs::create_dir_all(tmp.path().join(UNTRACKED_NESTED).parent().unwrap()).unwrap();
        fs::write(tmp.path().join(UNTRACKED_FILE), BASE_TEXT).unwrap();
        fs::write(tmp.path().join(UNTRACKED_NESTED), BASE_TEXT).unwrap();

        let expected: Vec<_> = listed
            .iter()
            .map(|path| ((*path).to_owned(), false, GitMark::Untracked))
            .collect();
        assert_eq!(marks(&repo), expected, "{NOT_EACH_FILE}");
    }

    #[test_case(true ; "a lock released while the write waits")]
    #[test_case(false ; "a lock held past the wait")]
    fn staging_waits_for_another_process_to_release_the_index_lock(released: bool) {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(TRACKED), EDITED_TEXT).unwrap();
        let lock = tmp.path().join(INDEX_LOCK);
        fs::write(&lock, "").unwrap();

        let staged = thread::scope(|scope| {
            if released {
                scope.spawn(|| {
                    thread::sleep(LOCK_HELD_FOR);
                    fs::remove_file(&lock).unwrap();
                });
            }
            repo.stage(TRACKED)
        });

        if released {
            assert!(staged.is_ok(), "{LOCK_NOT_AWAITED}: {staged:?}");
        } else {
            assert!(matches!(staged, Err(ScmError::Write(_))), "{LOCK_STOLEN}");
            assert!(lock.exists(), "{LOCK_STOLEN}");
        }
        assert_eq!(
            marks(&repo),
            vec![(TRACKED.to_owned(), released, GitMark::Modified)],
            "{WRONG_SIDE}"
        );
    }

    #[test]
    fn unstaging_puts_a_modification_back_on_the_worktree_side() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nchanged\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        assert!(marks(&repo)[0].1, "{WRONG_SIDE}");

        repo.unstage("tracked.txt").unwrap();

        assert_eq!(
            marks(&repo),
            vec![("tracked.txt".to_owned(), false, GitMark::Modified)],
            "{WRONG_SIDE}"
        );
    }

    #[test]
    fn unstaging_a_new_file_leaves_it_untracked() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("new.txt"), "hello\n").unwrap();
        repo.stage("new.txt").unwrap();

        repo.unstage("new.txt").unwrap();

        assert_eq!(
            marks(&repo),
            vec![("new.txt".to_owned(), false, GitMark::Untracked)],
            "{WRONG_SIDE}"
        );
    }

    #[test_case(SUBMODULE, |dir| { git(dir, &["update-index", "--add", "--cacheinfo", GITLINK_COMMITTED]); }, |dir| { git(dir, &["update-index", "--cacheinfo", GITLINK_STAGED]); } ; "a_submodule_pointer")]
    #[cfg_attr(unix, test_case(LINK, |dir| linked(dir, LINK_COMMITTED), |dir| linked(dir, LINK_STAGED) ; "a_symlink"))]
    fn unstaging_puts_back_what_head_holds_with_its_mode(
        path: &str,
        committed: fn(&Path),
        staged: fn(&Path),
    ) {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        committed(&dir);
        commit_at(&dir, SUBJECT, TEST_SECONDS);
        let at_head = git(&dir, &["ls-files", "--stage", path]);
        staged(&dir);
        assert_ne!(git(&dir, &["ls-files", "--stage", path]), at_head);

        Repo::discover(&dir).unwrap().unstage(path).unwrap();

        assert_eq!(git(&dir, &["ls-files", "--stage", path]), at_head);
    }

    #[test]
    fn unstaging_paths_another_write_staged_meanwhile_unstages_none_of_them() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nchanged\n").unwrap();
        fs::write(tmp.path().join(ADDED_FILE), BASE_TEXT).unwrap();
        repo.stage("tracked.txt").unwrap();
        repo.stage(ADDED_FILE).unwrap();
        let (dir, other) = (tmp.path().to_owned(), repo.clone());
        MEANWHILE.set(Some(Box::new(move || {
            fs::write(dir.join(ADDED_FILE), OURS_TEXT).unwrap();
            other.stage(ADDED_FILE).unwrap();
        })));

        let refused = repo.unstage_all(&["tracked.txt", ADDED_FILE]);

        assert!(
            matches!(&refused, Err(ScmError::Changed(path)) if path == ADDED_FILE),
            "{refused:?}"
        );
        assert_eq!(
            marks(&repo),
            vec![
                (ADDED_FILE.to_owned(), true, GitMark::Added),
                ("tracked.txt".to_owned(), true, GitMark::Modified),
            ],
            "{WRONG_SIDE}"
        );
        assert_eq!(
            repo.indexed_file(ADDED_FILE).unwrap().unwrap().bytes,
            OURS_TEXT.as_bytes()
        );
    }

    #[test]
    fn unstaging_after_head_moved_meanwhile_is_refused() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nchanged\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        let dir = tmp.path().to_owned();
        MEANWHILE.set(Some(Box::new(move || {
            commit_at(&dir, SUBJECT, TEST_SECONDS);
        })));

        let refused = repo.unstage("tracked.txt");

        assert!(
            matches!(&refused, Err(ScmError::Changed(path)) if path == HEAD),
            "{refused:?}"
        );
    }

    #[test]
    fn unstaging_a_file_where_head_has_a_folder_is_refused_and_leaves_the_index_alone() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        fs::create_dir(dir.join(FOLDER)).unwrap();
        fs::write(dir.join(FOLDER).join(MOVED_FROM), BASE_TEXT).unwrap();
        git(&dir, &["add", "."]);
        commit_at(&dir, SUBJECT, TEST_SECONDS);
        fs::remove_dir_all(dir.join(FOLDER)).unwrap();
        fs::write(dir.join(FOLDER), BASE_TEXT).unwrap();
        git(&dir, &["add", "-A"]);
        let staged = git(&dir, &["ls-files", "--stage"]);

        let refused = Repo::discover(&dir).unwrap().unstage(FOLDER);

        assert!(
            matches!(&refused, Err(ScmError::FolderInHead(path)) if path == FOLDER),
            "{refused:?}"
        );
        assert_eq!(git(&dir, &["ls-files", "--stage"]), staged);
    }

    #[cfg(unix)]
    fn linked(dir: &Path, target: &str) {
        let _ = fs::remove_file(dir.join(LINK));
        symlink(target, dir.join(LINK)).unwrap();
        git(dir, &["add", LINK]);
    }

    #[test]
    fn discarding_restores_the_indexed_content() {
        let (tmp, repo) = repository();
        let path = tmp.path().join("tracked.txt");
        fs::write(&path, "ruined\n").unwrap();

        discard_now(&repo, &["tracked.txt"]).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        assert!(marks(&repo).is_empty(), "{NOT_LISTED}");
    }

    #[test]
    fn discarding_an_untracked_file_removes_it() {
        let (tmp, repo) = repository();
        let path = tmp.path().join("new.txt");
        fs::write(&path, "hello\n").unwrap();

        discard_now(&repo, &["new.txt"]).unwrap();

        assert!(!path.exists(), "{NOT_LISTED}");
    }

    /// Discards `paths` as they stand now.
    fn discard_now(repo: &Repo, paths: &[&str]) -> Result<(), ScmError> {
        repo.discard(&repo.seen(paths)?)
    }

    #[test_case("new.txt", SAVED_AGAIN, |repo| fs::write(repo.workdir().join("new.txt"), SAVED_AGAIN).unwrap() ; "an_untracked_file_saved_again")]
    #[test_case("tracked.txt", SAVED_AGAIN, |repo| fs::write(repo.workdir().join("tracked.txt"), SAVED_AGAIN).unwrap() ; "a_tracked_file_saved_again")]
    #[test_case("tracked.txt", RUINED_TEXT, |repo| repo.stage("tracked.txt").unwrap() ; "a_tracked_file_staged")]
    fn a_discard_refuses_a_path_that_moved_since_it_was_seen(
        relative: &str,
        kept: &str,
        meanwhile: fn(&Repo),
    ) {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), RUINED_TEXT).unwrap();
        fs::write(tmp.path().join("new.txt"), RUINED_TEXT).unwrap();
        let seen = repo.seen(&[relative]).unwrap();
        meanwhile(&repo);

        let refused = repo.discard(&seen);

        assert!(
            matches!(&refused, Err(ScmError::Changed(path)) if path == relative),
            "{SEEN_IGNORED}: {refused:?}"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join(relative)).unwrap(),
            kept,
            "{SEEN_IGNORED}"
        );
    }

    #[test]
    fn discarding_paths_one_of_which_was_edited_meanwhile_discards_none_of_them() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(ADDED_FILE), BASE_TEXT).unwrap();
        repo.stage(ADDED_FILE).unwrap();
        fs::write(tmp.path().join("tracked.txt"), OURS_TEXT).unwrap();
        fs::write(tmp.path().join(ADDED_FILE), OURS_TEXT).unwrap();
        let dir = tmp.path().to_owned();
        MEANWHILE.set(Some(Box::new(move || {
            fs::write(dir.join(ADDED_FILE), THEIRS_TEXT).unwrap();
        })));

        let refused = discard_now(&repo, &["tracked.txt", ADDED_FILE]);

        assert!(
            matches!(&refused, Err(ScmError::Changed(path)) if path == ADDED_FILE),
            "{refused:?}"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("tracked.txt")).unwrap(),
            OURS_TEXT
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join(ADDED_FILE)).unwrap(),
            THEIRS_TEXT
        );
        assert_eq!(leftovers(tmp.path()), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn discarding_paths_one_of_which_another_program_holds_discards_none_of_them() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(ADDED_FILE), BASE_TEXT).unwrap();
        repo.stage(ADDED_FILE).unwrap();
        fs::write(tmp.path().join("tracked.txt"), OURS_TEXT).unwrap();
        fs::write(tmp.path().join(ADDED_FILE), OURS_TEXT).unwrap();
        let held = fs::File::open(tmp.path().join(ADDED_FILE)).unwrap();
        held.lock().unwrap();

        let refused = discard_now(&repo, &["tracked.txt", ADDED_FILE]);

        assert!(matches!(refused, Err(ScmError::Write(_))), "{refused:?}");
        for path in ["tracked.txt", ADDED_FILE] {
            assert_eq!(
                fs::read_to_string(tmp.path().join(path)).unwrap(),
                OURS_TEXT
            );
        }
        assert_eq!(leftovers(tmp.path()), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn discarding_a_file_made_executable_meanwhile_keeps_it() {
        let (tmp, repo) = repository();
        let edited = tmp.path().join("tracked.txt");
        fs::write(&edited, OURS_TEXT).unwrap();
        let made_executable = edited.clone();
        MEANWHILE.set(Some(Box::new(move || {
            fs::set_permissions(
                &made_executable,
                fs::Permissions::from_mode(EXECUTABLE_MODE),
            )
            .unwrap();
        })));

        let refused = discard_now(&repo, &["tracked.txt"]);

        assert!(
            matches!(&refused, Err(ScmError::Changed(path)) if path == "tracked.txt"),
            "{refused:?}"
        );
        assert_eq!(fs::read_to_string(&edited).unwrap(), OURS_TEXT);
        assert_eq!(
            fs::metadata(&edited).unwrap().permissions().mode() & EXECUTABLE_MODE,
            EXECUTABLE_MODE
        );
    }

    #[test]
    fn discarding_paths_another_write_staged_meanwhile_discards_none_of_them() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), OURS_TEXT).unwrap();
        let other = repo.clone();
        MEANWHILE.set(Some(Box::new(move || {
            other.stage("tracked.txt").unwrap();
        })));

        let refused = discard_now(&repo, &["tracked.txt"]);

        assert!(
            matches!(&refused, Err(ScmError::Changed(path)) if path == "tracked.txt"),
            "{refused:?}"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("tracked.txt")).unwrap(),
            OURS_TEXT
        );
    }

    #[test]
    fn discarding_a_conflicted_path_is_refused_and_keeps_the_file() {
        let (tmp, repo) = repository();
        repo.record_conflict("tracked.txt", ALL_STAGES).unwrap();
        fs::write(tmp.path().join("tracked.txt"), MARKED_TEXT).unwrap();

        let refused = discard_now(&repo, &["tracked.txt"]);

        assert!(
            matches!(&refused, Err(ScmError::Unmerged(path)) if path == "tracked.txt"),
            "{refused:?}"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("tracked.txt")).unwrap(),
            MARKED_TEXT
        );
    }

    #[cfg(unix)]
    #[test]
    fn discarding_a_file_turned_into_a_link_leaves_what_the_link_points_at_alone() {
        let (tmp, repo) = repository();
        let outside = TempDir::new().unwrap();
        let target = outside.path().join(MOVED_FROM);
        fs::write(&target, THEIRS_TEXT).unwrap();
        fs::remove_file(tmp.path().join("tracked.txt")).unwrap();
        symlink(&target, tmp.path().join("tracked.txt")).unwrap();

        discard_now(&repo, &["tracked.txt"]).unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), THEIRS_TEXT);
        let restored = tmp.path().join("tracked.txt");
        assert!(!fs::symlink_metadata(&restored).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(restored).unwrap(), "one\ntwo\n");
    }

    #[cfg(unix)]
    #[test]
    fn discarding_a_link_turned_into_a_file_puts_the_link_back() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        linked(&dir, LINK_COMMITTED);
        commit_at(&dir, SUBJECT, TEST_SECONDS);
        fs::remove_file(dir.join(LINK)).unwrap();
        fs::write(dir.join(LINK), BASE_TEXT).unwrap();

        discard_now(&Repo::discover(&dir).unwrap(), &[LINK]).unwrap();

        assert_eq!(
            fs::read_link(dir.join(LINK)).unwrap(),
            Path::new(LINK_COMMITTED)
        );
    }

    /// What a write left in `dir` or its git directory that only it should have made.
    fn leftovers(dir: &Path) -> Vec<String> {
        [dir.to_owned(), dir.join(".git")]
            .iter()
            .flat_map(|folder| fs::read_dir(folder).unwrap())
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".caudra-tmp-") || name.starts_with("caudra-discard-"))
            .collect()
    }

    #[test]
    fn staging_a_deleted_file_records_the_deletion() {
        let (tmp, repo) = repository();
        fs::remove_file(tmp.path().join("tracked.txt")).unwrap();

        repo.stage("tracked.txt").unwrap();

        assert_eq!(
            marks(&repo),
            vec![("tracked.txt".to_owned(), true, GitMark::Deleted)],
            "{WRONG_SIDE}"
        );
    }

    #[test]
    fn the_two_sides_of_a_worktree_change_are_the_index_and_the_disk() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();

        let (old, new) = repo.sides("tracked.txt", None, false).unwrap();

        assert_eq!(old, "one\ntwo\n");
        assert_eq!(new, "one\nthree\n");
    }

    #[test]
    fn the_two_sides_of_a_staged_change_are_head_and_the_index() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();
        repo.stage("tracked.txt").unwrap();

        let (old, new) = repo.sides("tracked.txt", None, true).unwrap();

        assert_eq!(old, "one\ntwo\n");
        assert_eq!(new, "one\nthree\n");
    }

    /// [`RENAME_SOURCE`] committed with [`BEFORE_RENAME`], then moved on disk
    /// to [`RENAME_TARGET`] and given one more line.
    fn renamed() -> (TempDir, Repo) {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(RENAME_SOURCE), BEFORE_RENAME).unwrap();
        repo.stage(RENAME_SOURCE).unwrap();
        commit(tmp.path(), "add the file to move");
        fs::remove_file(tmp.path().join(RENAME_SOURCE)).unwrap();
        fs::write(tmp.path().join(RENAME_TARGET), AFTER_RENAME).unwrap();
        (tmp, repo)
    }

    fn stage_rename(repo: &Repo) {
        repo.stage(RENAME_SOURCE).unwrap();
        repo.stage(RENAME_TARGET).unwrap();
    }

    fn renames(repo: &Repo) -> Vec<(String, Option<String>, bool, GitMark)> {
        repo.status()
            .unwrap()
            .into_iter()
            .map(|change| (change.relative, change.from, change.staged, change.mark))
            .collect()
    }

    fn listed_rename(staged: bool) -> Vec<(String, Option<String>, bool, GitMark)> {
        vec![(
            RENAME_TARGET.to_owned(),
            Some(RENAME_SOURCE.to_owned()),
            staged,
            GitMark::Renamed,
        )]
    }

    #[test_case(false ; "moved on disk")]
    #[test_case(true ; "staged")]
    fn a_rename_is_listed_once_and_diffed_against_its_old_path(staged: bool) {
        let (_tmp, repo) = renamed();
        if staged {
            stage_rename(&repo);
        }

        assert_eq!(renames(&repo), listed_rename(staged), "{NOT_RENAMED}");
        let (old, new) = repo
            .sides(RENAME_TARGET, Some(RENAME_SOURCE), staged)
            .unwrap();
        assert_eq!(old, BEFORE_RENAME, "{WRONG_SIDE}");
        assert_eq!(new, AFTER_RENAME, "{WRONG_SIDE}");
    }

    #[test]
    fn unstaging_both_paths_of_a_rename_puts_it_back_on_disk_only() {
        let (_tmp, repo) = renamed();
        stage_rename(&repo);

        repo.unstage(RENAME_TARGET).unwrap();
        repo.unstage(RENAME_SOURCE).unwrap();

        assert_eq!(renames(&repo), listed_rename(false), "{WRONG_SIDE}");
    }

    #[test]
    fn a_committed_rename_is_listed_with_its_old_path_and_both_sides() {
        let (tmp, repo) = renamed();
        stage_rename(&repo);
        commit(tmp.path(), "move the file");
        let id = repo.log().unwrap()[0].id.clone();

        let listed = repo.commit_files(&id).unwrap();

        let touched: Vec<(&str, Option<&str>, GitMark)> = listed
            .files
            .iter()
            .map(|file| (file.relative.as_str(), file.from.as_deref(), file.mark))
            .collect();
        assert_eq!(
            touched,
            vec![(RENAME_TARGET, Some(RENAME_SOURCE), GitMark::Renamed)],
            "{NOT_RENAMED}"
        );
        let (old, new) = repo
            .commit_sides(&id, RENAME_TARGET, Some(RENAME_SOURCE))
            .unwrap();
        assert_eq!(old, BEFORE_RENAME, "{WRONG_SIDE}");
        assert_eq!(new, AFTER_RENAME, "{WRONG_SIDE}");
    }

    #[test]
    fn a_range_lists_every_path_its_commits_changed_together_with_renames() {
        let (tmp, repo) = renamed();
        let base = repo.log().unwrap()[0].id.clone();
        stage_rename(&repo);
        commit(tmp.path(), "move the file");
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), "edit the tracked file");

        let listed = repo.range_files(&base, "HEAD").unwrap();

        let touched: Vec<(&str, Option<&str>, GitMark, Option<LineStats>)> = listed
            .files
            .iter()
            .map(|file| {
                (
                    file.relative.as_str(),
                    file.from.as_deref(),
                    file.mark,
                    file.stats.clone(),
                )
            })
            .collect();
        assert_eq!(
            touched,
            vec![
                (
                    RENAME_TARGET,
                    Some(RENAME_SOURCE),
                    GitMark::Renamed,
                    Some(LineStats {
                        additions: 1,
                        deletions: 0
                    })
                ),
                (
                    "tracked.txt",
                    None,
                    GitMark::Modified,
                    Some(LineStats {
                        additions: 1,
                        deletions: 1
                    })
                ),
            ],
            "{NOT_RENAMED}"
        );
        let (old, new) = repo
            .range_sides(&base, "HEAD", RENAME_TARGET, Some(RENAME_SOURCE))
            .unwrap();
        assert_eq!(
            old.as_deref(),
            Some(BEFORE_RENAME.as_bytes()),
            "{WRONG_SIDE}"
        );
        assert_eq!(
            new.as_deref(),
            Some(AFTER_RENAME.as_bytes()),
            "{WRONG_SIDE}"
        );
    }

    #[test]
    fn the_log_reads_back_the_commits_that_were_made() {
        let (_tmp, repo) = repository();
        let log = repo.log().unwrap();

        assert_eq!(log.len(), 1);
        assert_eq!(log[0].summary, "initial");
        assert_eq!(log[0].id.len(), ID_LENGTH);
    }

    #[test]
    fn the_log_keeps_the_message_past_its_subject() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), &format!("{SUBJECT}\n\n{BODY}"));

        let log = repo.log().unwrap();

        assert_eq!(log[0].summary, SUBJECT, "{NO_MESSAGE}");
        assert_eq!(log[0].body.as_deref(), Some(BODY), "{NO_MESSAGE}");
    }

    #[test]
    fn a_commit_that_is_all_subject_has_no_body() {
        let (_tmp, repo) = repository();
        assert_eq!(repo.log().unwrap()[0].body, None, "{NO_MESSAGE}");
    }

    /// A body ends where the message does, trailers included: the reader opened
    /// the commit to read them.
    #[test]
    fn a_trailer_stays_part_of_the_body() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), &format!("{SUBJECT}\n\n{BODY}\n\n{TRAILER}"));

        let body = repo.log().unwrap()[0].body.clone().expect("a body");

        assert!(body.ends_with(TRAILER), "{NO_MESSAGE}");
    }

    /// The row fits the subject to the width it has, so clipping it this far
    /// upstream only cost the detail view the true subject.
    #[test]
    fn a_long_subject_is_not_clipped_on_the_way_in() {
        let (tmp, repo) = repository();
        let subject = "s".repeat(LONG_SUBJECT);
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), &subject);

        assert_eq!(repo.log().unwrap()[0].summary, subject, "{NO_MESSAGE}");
    }

    /// A graph page carries a subject and a body no longer than it shows, each ending in a
    /// marker where it was cut.
    #[test]
    fn a_page_cuts_a_message_past_what_it_carries() {
        let (tmp, repo) = repository();
        let subject = "s".repeat(2 * MAX_PAGE_LINE_BYTES);
        let body = "b".repeat(2 * MAX_PAGE_BODY_BYTES);
        commit(tmp.path(), &format!("{subject}\n\n{body}"));

        let page = repo.graph(&HistorySource::Auto, 0, PAGE).unwrap();
        let commit = &page.history.commits[0].commit;

        assert_eq!(commit.summary.len(), MAX_PAGE_LINE_BYTES);
        assert!(commit.summary.ends_with(LINE_CUT));
        let shown = commit.body.as_deref().expect("a body");
        assert_eq!(shown.len(), MAX_PAGE_BODY_BYTES);
        assert!(shown.ends_with(BODY_CUT));
    }

    /// A page of commits whose messages together outgrow what one answer carries stops where
    /// they run out, and the next page goes on from there.
    #[test]
    fn a_page_stops_where_its_bytes_run_out() {
        let (tmp, repo) = repository();
        let body = "b".repeat(MAX_PAGE_BODY_BYTES);
        let made = MAX_GRAPH_PAGE_BYTES / MAX_PAGE_BODY_BYTES + 1;
        for index in 0..made {
            commit(tmp.path(), &format!("{index}\n\n{body}"));
        }

        let first = repo.graph(&HistorySource::Auto, 0, made + 1).unwrap();
        let shown = first.history.commits.len();
        let rest = repo.graph(&HistorySource::Auto, shown, made + 1).unwrap();

        assert!(shown < made, "{shown}");
        assert_eq!(first.history.next, Some(shown));
        assert_eq!(shown + rest.history.commits.len(), made + 1);
        assert!(json_bytes(&first.history.commits) <= MAX_GRAPH_PAGE_BYTES);
        let laid = first.layout.rows.iter().filter(|row| row.id.is_some());
        assert_eq!(laid.count(), shown);
    }

    #[test_case(0, false, 1 ; "a_commit_past_the_budget_still_shows")]
    #[test_case(2, false, 2 ; "as_many_as_fit")]
    #[test_case(3, false, 3 ; "all_that_fit")]
    #[test_case(2, true, 1 ; "rows_take_from_the_budget")]
    fn a_page_holds_the_commits_its_budget_fits(budget_commits: usize, rowed: bool, fit: usize) {
        let (_tmp, repo) = repository();
        let page = repo.graph(&HistorySource::Auto, 0, PAGE).unwrap();
        let commits = vec![page.history.commits[0].clone(); 3];
        let row = page
            .layout
            .rows
            .iter()
            .find(|row| row.id.is_some())
            .unwrap();
        let rows = match rowed {
            true => vec![row.clone(); commits.len()],
            false => Vec::new(),
        };
        let budget = budget_commits * json_bytes(&commits[0]);

        assert_eq!(fitting(&commits, &rows, budget), fit);
    }

    /// A comparison is remembered with where the history it was made over ends.
    #[test]
    fn a_comparison_is_remembered_with_the_edge_of_its_history() {
        let key = Path::new(REMEMBERING);
        let known = KnownApart {
            left: UNREADABLE_BLOB.to_owned(),
            right: UNREADABLE_BLOB.to_owned(),
            edge: SHALLOW_EDGE,
            apart: None,
        };

        remember(key, vec![known.clone()]).unwrap();

        assert_eq!(remembered(key), [known]);
    }

    /// Comparisons handed back with one that names no commit are none of them remembered, and
    /// what was remembered before stays.
    #[test]
    fn comparisons_naming_no_commit_are_not_remembered() {
        let key = Path::new(REMEMBERING);
        let pair = |left: &str| KnownApart {
            left: left.to_owned(),
            right: UNREADABLE_BLOB.to_owned(),
            edge: 0,
            apart: None,
        };
        let kept = pair(UNREADABLE_BLOB);
        remember(key, vec![kept.clone()]).unwrap();

        let refused = remember(
            key,
            vec![pair(&"a".repeat(UNREADABLE_BLOB.len())), pair(NOT_LISTED)],
        );

        assert!(refused.is_err());
        assert_eq!(remembered(key), [kept]);
    }

    /// A comparison that would take what is remembered past its most replaces all of it, and one
    /// that fits joins it.
    #[test_case(MAX_REMEMBERED_COMPARISONS - 1, MAX_REMEMBERED_COMPARISONS - 1 ; "one_that_fits")]
    #[test_case(MAX_REMEMBERED_COMPARISONS, 0 ; "one_past_the_most")]
    fn remembering_past_the_most_starts_over(held: usize, kept: usize) {
        let pairs = |count: usize| -> Vec<KnownApart> {
            (0..count)
                .map(|index| KnownApart {
                    left: format!("{index:0width$x}", width = UNREADABLE_BLOB.len()),
                    right: UNREADABLE_BLOB.to_owned(),
                    edge: 0,
                    apart: None,
                })
                .collect()
        };
        let (full, other) = (Path::new(REMEMBERING), Path::new(NOT_LISTED));
        remember(full, pairs(held)).unwrap();

        remember(other, pairs(1)).unwrap();

        assert_eq!(remembered(full).len(), kept);
        assert_eq!(remembered(other).len(), 1);
    }

    #[test_case("é", MAX_PAGE_LINE_BYTES ; "between_characters")]
    #[test_case("a", MAX_PAGE_LINE_BYTES + 1 ; "one_byte_past_a_line")]
    fn a_message_past_a_line_is_cut(character: &str, count: usize) {
        let mut text = character.repeat(count);

        shorten(&mut text, MAX_PAGE_LINE_BYTES, LINE_CUT);

        assert!(text.len() <= MAX_PAGE_LINE_BYTES, "{}", text.len());
        assert!(text.ends_with(LINE_CUT));
    }

    #[test]
    fn the_log_names_who_made_the_commit_and_when() {
        let (_tmp, repo) = repository();
        let log = repo.log().unwrap();

        assert_eq!(log[0].author, TEST_AUTHOR, "{NO_MESSAGE}");
        assert_eq!(log[0].email, TEST_EMAIL, "{NO_MESSAGE}");
        assert_eq!(log[0].committed, TEST_SECONDS, "{NO_MESSAGE}");
    }

    #[test]
    fn a_root_commit_names_its_parents_as_none() {
        let (_tmp, repo) = repository();
        assert!(repo.log().unwrap()[0].parents.is_empty(), "{NO_PARENT}");
    }

    #[test]
    fn a_later_commit_names_the_one_before_it() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), "second");

        let log = repo.log().unwrap();

        assert_eq!(log.len(), 2, "{NOT_LISTED}");
        assert_eq!(log[0].parents, vec![log[1].id.clone()], "{NO_PARENT}");
    }

    #[test]
    fn a_root_commit_is_read_against_the_empty_tree() {
        let (_tmp, repo) = repository();
        let id = repo.log().unwrap()[0].id.clone();

        let listed = repo.commit_files(&id).unwrap();

        assert_eq!(listed.files.len(), 1, "{NOT_LISTED}");
        assert_eq!(listed.files[0].relative, "tracked.txt");
        assert_eq!(listed.files[0].mark, GitMark::Added, "{WRONG_SIDE}");
        assert!(!listed.truncated, "{NOT_LISTED}");

        let (old, new) = repo.commit_sides(&id, "tracked.txt", None).unwrap();
        assert!(old.is_empty(), "{WRONG_SIDE}");
        assert_eq!(new, "one\ntwo\n", "{WRONG_SIDE}");
    }

    #[test]
    fn a_commit_is_read_against_its_first_parent() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "one\nthree\n").unwrap();
        fs::write(tmp.path().join("added.txt"), "fresh\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        repo.stage("added.txt").unwrap();
        commit(tmp.path(), "second");
        let id = repo.log().unwrap()[0].id.clone();

        let listed = repo.commit_files(&id).unwrap();

        let touched: Vec<(&str, GitMark)> = listed
            .files
            .iter()
            .map(|file| (file.relative.as_str(), file.mark))
            .collect();
        assert_eq!(
            touched,
            vec![
                ("added.txt", GitMark::Added),
                ("tracked.txt", GitMark::Modified)
            ],
            "{NOT_LISTED}"
        );

        let (old, new) = repo.commit_sides(&id, "tracked.txt", None).unwrap();
        assert_eq!(old, "one\ntwo\n", "{WRONG_SIDE}");
        assert_eq!(new, "one\nthree\n", "{WRONG_SIDE}");
    }

    #[test]
    fn a_path_a_commit_deleted_reads_as_empty_on_the_new_side() {
        let (tmp, repo) = repository();
        fs::remove_file(tmp.path().join("tracked.txt")).unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), "second");
        let id = repo.log().unwrap()[0].id.clone();

        let listed = repo.commit_files(&id).unwrap();

        assert_eq!(listed.files[0].mark, GitMark::Deleted, "{WRONG_SIDE}");
        let (old, new) = repo.commit_sides(&id, "tracked.txt", None).unwrap();
        assert_eq!(old, "one\ntwo\n", "{WRONG_SIDE}");
        assert!(new.is_empty(), "{WRONG_SIDE}");
    }

    #[test]
    fn a_revision_reads_the_bytes_its_commit_holds() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "three\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        commit(tmp.path(), "second");

        let first = git(tmp.path(), &["rev-parse", "HEAD~1"]);
        let at = |revision, relative| at_revision(&repo, revision, relative);

        assert_eq!(
            at(first.trim(), "tracked.txt").unwrap(),
            Some(b"one\ntwo\n".to_vec())
        );
        assert_eq!(
            at("HEAD", "tracked.txt").unwrap(),
            Some(b"three\n".to_vec())
        );
        assert_eq!(at("HEAD", "missing.txt").unwrap(), None);
        assert!(matches!(
            at("no-such-branch", "tracked.txt"),
            Err(ScmError::UnknownCommit(_))
        ));
    }

    #[test]
    fn a_revision_reads_through_an_annotated_tag() {
        let (tmp, repo) = repository();
        git(tmp.path(), &["tag", "-a", "-m", "release", "v1"]);

        assert_eq!(
            at_revision(&repo, "v1", "tracked.txt").unwrap(),
            Some(b"one\ntwo\n".to_vec())
        );
    }

    #[test]
    fn a_revision_naming_no_commit_is_refused_before_its_object_is_read() {
        let (tmp, repo) = repository();
        let blob = git(tmp.path(), &["rev-parse", "HEAD:tracked.txt"]);
        let tree = git(tmp.path(), &["rev-parse", "HEAD^{tree}"]);
        let (directory, name) = UNREADABLE_BLOB.split_at(2);
        let objects = tmp.path().join(".git/objects").join(directory);
        fs::create_dir_all(&objects).unwrap();
        let mut object = deflate::Write::new(Vec::new(), Compression::BEST_SPEED);
        write!(object, "blob {}\0", MAX_FILE_BYTES * 1024).unwrap();
        object.flush().unwrap();
        fs::write(objects.join(name), object.into_inner()).unwrap();
        let written = tmp.path().join("written");
        let option = format!("--output={}", written.display());
        let long = "a".repeat(MAX_REVISION_BYTES + 1);

        for revision in [
            blob.trim(),
            tree.trim(),
            UNREADABLE_BLOB,
            "HEAD:tracked.txt",
            ":/initial",
            &option,
            &long,
        ] {
            assert!(
                matches!(
                    at_revision(&repo, revision, "tracked.txt"),
                    Err(ScmError::UnknownCommit(_))
                ),
                "{revision}"
            );
        }
        assert!(!written.exists());
    }

    #[test]
    fn change_bytes_are_the_sides_a_diff_compares() {
        const BINARY: [u8; 4] = [0, 159, 146, 150];
        let (tmp, repo) = repository();
        fs::write(tmp.path().join("tracked.txt"), "staged\n").unwrap();
        repo.stage("tracked.txt").unwrap();
        fs::write(tmp.path().join("tracked.txt"), "working\n").unwrap();
        fs::write(tmp.path().join("new.bin"), BINARY).unwrap();

        let sides = |relative, staged| repo.side_bytes(relative, None, staged).unwrap();

        assert_eq!(
            sides("tracked.txt", true),
            (Some(b"one\ntwo\n".to_vec()), Some(b"staged\n".to_vec()))
        );
        assert_eq!(
            sides("tracked.txt", false),
            (Some(b"staged\n".to_vec()), Some(b"working\n".to_vec()))
        );
        assert_eq!(sides("new.bin", false), (None, Some(BINARY.to_vec())));
    }

    #[test]
    fn a_directory_outside_any_repository_is_refused() {
        let tmp = TempDir::new().unwrap();
        assert!(Repo::discover(tmp.path()).is_err());
    }

    #[test]
    fn the_head_label_names_the_branch() {
        let (_tmp, repo) = repository();
        let label = repo.head_label().expect("a branch");
        assert!(!label.is_empty(), "{NOT_LISTED}");
        assert_eq!(BString::from(label.as_str()).to_string(), label);
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        git_at(dir, args, TEST_SECONDS)
    }

    /// Runs git in `dir` as the test identity, with its clock at `seconds`.
    fn git_at(dir: &Path, args: &[&str], seconds: i64) -> String {
        let date = format!("{seconds} +0000");
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", dir.join(NO_GLOBAL_CONFIG))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", TEST_AUTHOR)
            .env("GIT_AUTHOR_EMAIL", TEST_EMAIL)
            .env("GIT_COMMITTER_NAME", TEST_AUTHOR)
            .env("GIT_COMMITTER_EMAIL", TEST_EMAIL)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Commits whatever is staged, or nothing, at `seconds`, and returns the
    /// new commit's id.
    fn commit_at(dir: &Path, message: &str, seconds: i64) -> String {
        git_at(
            dir,
            &["commit", "-q", "--allow-empty", "-m", message],
            seconds,
        );
        git(dir, &["rev-parse", "HEAD"])
    }

    /// Commits `messages` one second apart, starting at [`TEST_SECONDS`].
    fn commit_all(dir: &Path, messages: &[&str]) -> Vec<String> {
        (TEST_SECONDS..)
            .zip(messages)
            .map(|(seconds, message)| commit_at(dir, message, seconds))
            .collect()
    }

    fn git_repo(root: &Path, name: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", MAIN]);
        dir
    }

    /// `origin` holding `messages` on `main`, and a clone of it tracking it.
    fn cloned(messages: &[&str]) -> (TempDir, PathBuf, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let origin = git_repo(tmp.path(), ORIGIN);
        commit_all(&origin, messages);
        git(tmp.path(), &["clone", "-q", ORIGIN, CLONE]);
        let clone = tmp.path().join(CLONE);
        (tmp, origin, clone)
    }

    fn summaries(repo: &Repo, source: &HistorySource) -> Vec<String> {
        repo.history(source, 0, PAGE)
            .unwrap()
            .commits
            .into_iter()
            .map(|commit| commit.commit.summary)
            .collect()
    }

    #[test]
    fn history_reads_a_chain_newest_first() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        let mut ids = commit_all(&dir, &["one", "two", "three"]);

        let page = Repo::discover(&dir)
            .unwrap()
            .history(&HistorySource::Auto, 0, PAGE)
            .unwrap();

        let listed: Vec<String> = page.commits.iter().map(|c| c.commit.id.clone()).collect();
        assert_eq!(
            page.commits[0].commit.parents,
            vec![ids[1].clone()],
            "{NO_PARENT}"
        );
        assert_eq!(page.head.as_ref(), Some(&ids[2]), "{WRONG_REFS}");
        assert_eq!(page.next, None, "{OUT_OF_ORDER}");
        ids.reverse();
        assert_eq!(listed, ids, "{OUT_OF_ORDER}");
    }

    /// `side1` is newer than everything on `main`, yet its child `side2` has
    /// to come first, and `main1` is the newest commit ready after the merge.
    #[test]
    fn history_puts_children_before_parents_against_the_clock() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        commit_at(&dir, "base", TEST_SECONDS);
        git(&dir, &["checkout", "-q", "-b", SIDE]);
        commit_at(&dir, "side1", TEST_SECONDS + 10);
        commit_at(&dir, "side2", TEST_SECONDS + 1);
        git(&dir, &["checkout", "-q", MAIN]);
        commit_at(&dir, "main1", TEST_SECONDS + 5);
        git_at(
            &dir,
            &["merge", "-q", "--no-ff", "-m", "merge", SIDE],
            TEST_SECONDS + 11,
        );

        assert_eq!(
            summaries(&Repo::discover(&dir).unwrap(), &HistorySource::Auto),
            ["merge", "main1", "side2", "side1", "base"],
            "{OUT_OF_ORDER}"
        );
    }

    #[test_case(HistorySource::Auto, &["main1", "base"] ; "auto follows head")]
    #[test_case(HistorySource::all(), &["side1", "main1", "base"] ; "all follows every branch")]
    #[test_case(HistorySource::Ref(SIDE.to_owned()), &["side1", "base"] ; "a branch by short name")]
    #[test_case(HistorySource::Ref("refs/heads/side".to_owned()), &["side1", "base"] ; "a branch by full name")]
    fn history_walks_from_the_source_tips(source: HistorySource, expected: &[&str]) {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        commit_at(&dir, "base", TEST_SECONDS);
        commit_at(&dir, "main1", TEST_SECONDS + 1);
        git(&dir, &["checkout", "-q", "-b", SIDE, "HEAD~1"]);
        commit_at(&dir, "side1", TEST_SECONDS + 2);
        git(&dir, &["checkout", "-q", MAIN]);

        assert_eq!(
            summaries(&Repo::discover(&dir).unwrap(), &source),
            expected,
            "{OUT_OF_ORDER}"
        );
    }

    /// A clone of `origin` on `main` at `base`, with a local `topic` left at
    /// `base` behind its upstream at `topic1`, `origin/far` at `far1`, a tag
    /// at `tagged` that no branch reaches, and the remote `origin/fork`, whose
    /// `extra` holds `fork1`.
    #[test_case(HistorySource::Local, &["base"] ; "local leaves out the upstreams")]
    #[test_case(HistorySource::Tracked, &["topic1", "base"] ; "tracked takes in each upstream")]
    #[test_case(HistorySource::all(), &["fork1", "tagged", "topic1", "far1", "base"] ; "all takes in every remote and tag")]
    #[test_case(HistorySource::All { hidden_remotes: vec![NESTED_REMOTE.to_owned()] }, &["tagged", "topic1", "far1", "base"] ; "a hidden remote is left out")]
    #[test_case(HistorySource::All { hidden_remotes: vec![ORIGIN.to_owned()] }, &["fork1", "tagged", "base"] ; "hiding a remote leaves the longer one it prefixes")]
    fn each_source_walks_its_own_tips(source: HistorySource, expected: &[&str]) {
        let (_tmp, repo) = remotes_and_tags();

        assert_eq!(summaries(&repo, &source), expected, "{OUT_OF_ORDER}");
    }

    #[test_case(HistorySource::all(), &["fork1", "topic1", "far1"] ; "all")]
    #[test_case(HistorySource::Auto, &[] ; "auto")]
    fn only_commits_no_local_branch_tag_or_upstream_reaches_are_remote_only(
        source: HistorySource,
        expected: &[&str],
    ) {
        let (_tmp, repo) = remotes_and_tags();

        let page = repo.graph(&source, 0, PAGE).unwrap();

        let remote_only: Vec<&str> = page
            .history
            .commits
            .iter()
            .filter(|commit| commit.remote_only)
            .map(|commit| commit.commit.summary.as_str())
            .collect();
        assert_eq!(remote_only, expected, "{WRONG_REFS}");
    }

    #[test]
    fn a_remote_commit_a_local_branch_outside_the_walk_reaches_is_not_remote_only() {
        let (_tmp, repo) = remotes_and_tags();
        git(repo.workdir(), &["branch", "past-far", "origin/far"]);
        let source = HistorySource::Ref("origin/far".to_owned());

        let page = repo.graph(&source, 0, PAGE).unwrap();

        assert!(
            page.history
                .commits
                .iter()
                .all(|commit| !commit.remote_only),
            "{WRONG_REFS}"
        );
    }

    /// The history [`each_source_walks_its_own_tips`] describes.
    fn remotes_and_tags() -> (TempDir, Repo) {
        let tmp = TempDir::new().unwrap();
        let origin = git_repo(tmp.path(), ORIGIN);
        commit_at(&origin, "base", TEST_SECONDS);
        git(&origin, &["checkout", "-q", "-b", "far"]);
        commit_at(&origin, "far1", TEST_SECONDS + 1);
        git(&origin, &["checkout", "-q", "-b", "topic", MAIN]);
        commit_at(&origin, "topic1", TEST_SECONDS + 2);
        git(&origin, &["checkout", "-q", MAIN]);
        git(tmp.path(), &["clone", "-q", ORIGIN, FORK]);
        let fork = tmp.path().join(FORK);
        git(&fork, &["checkout", "-q", "-b", "extra"]);
        commit_at(&fork, "fork1", TEST_SECONDS + 4);
        git(tmp.path(), &["clone", "-q", ORIGIN, CLONE]);
        let clone = tmp.path().join(CLONE);
        git(&clone, &["branch", "-q", "topic", "origin/topic"]);
        git(&clone, &["update-ref", "refs/heads/topic", MAIN]);
        git(&clone, &["checkout", "-q", "--detach"]);
        commit_at(&clone, "tagged", TEST_SECONDS + 3);
        git(&clone, &["tag", "v0"]);
        git(&clone, &["checkout", "-q", MAIN]);
        // Recent git refuses to `remote add` a name nested in another remote's.
        let config = |key: &str, value: &str| {
            git(
                &clone,
                &["config", &format!("remote.{NESTED_REMOTE}.{key}"), value],
            )
        };
        config("url", fork.to_str().unwrap());
        config(
            "fetch",
            &format!("+refs/heads/*:refs/remotes/{NESTED_REMOTE}/*"),
        );
        git(&clone, &["fetch", "-q", NESTED_REMOTE]);
        let repo = Repo::discover(&clone).unwrap();
        (tmp, repo)
    }

    #[test_case("origin/topic", &["origin"], Some(("origin", "topic")) ; "one remote")]
    #[test_case("origin/fork/topic", &["origin", "origin/fork"], Some(("origin/fork", "topic")) ; "the longest remote wins")]
    #[test_case("origin/topic", &["origin", "origin/fork"], Some(("origin", "topic")) ; "a longer remote must match whole")]
    #[test_case("origin/", &["origin"], None ; "no branch")]
    #[test_case("upstream/topic", &["origin"], None ; "no such remote")]
    fn a_remote_branch_splits_at_its_remote(
        name: &str,
        remotes: &[&str],
        expected: Option<(&str, &str)>,
    ) {
        assert_eq!(split_remote_branch(name, remotes.iter().copied()), expected);
    }

    #[test_case(&[(RefKind::Remote, "origin/fork/topic")], Some("topic") ; "a remote branch leaves out its remote")]
    #[test_case(&[(RefKind::Remote, "origin/topic"), (RefKind::Branch, "mine")], Some("mine") ; "a local branch comes first")]
    #[test_case(&[(RefKind::Tag, "v1"), (RefKind::Head, DETACHED_HEAD)], None ; "a tag or a detached head names nothing")]
    fn a_line_is_named_by_the_branch_it_opens_at(refs: &[(RefKind, &str)], expected: Option<&str>) {
        let refs: Vec<Ref> = refs
            .iter()
            .map(|(kind, name)| Ref {
                kind: *kind,
                name: (*name).to_owned(),
            })
            .collect();
        let remotes = [ORIGIN.to_owned(), NESTED_REMOTE.to_owned()];

        assert_eq!(lane_name(&refs, &remotes), expected, "{WRONG_REFS}");
    }

    #[test]
    fn a_fetch_records_when_it_ran_and_a_clone_does_not() {
        let (_tmp, _origin, clone) = cloned(&["one"]);
        let repo = Repo::discover(&clone).unwrap();
        assert_eq!(repo.fetched_at().unwrap(), None, "{NOT_FETCHED}");

        git(&clone, &["fetch", "-q", ORIGIN]);

        assert!(repo.fetched_at().unwrap().is_some(), "{NOT_FETCHED}");
    }

    #[test]
    fn a_fetch_in_another_worktree_counts() {
        let (tmp, _origin, clone) = cloned(&["one"]);
        let linked = tmp.path().join(SIDE);
        git(
            &clone,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                SIDE,
                linked.to_str().unwrap(),
            ],
        );

        git(&linked, &["fetch", "-q", ORIGIN]);

        assert!(
            Repo::discover(&clone)
                .unwrap()
                .fetched_at()
                .unwrap()
                .is_some(),
            "{NOT_FETCHED}"
        );
    }

    #[test]
    fn history_refuses_a_ref_that_does_not_exist() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        commit_all(&dir, &["one"]);

        let refused =
            Repo::discover(&dir)
                .unwrap()
                .history(&HistorySource::Ref(SIDE.to_owned()), 0, PAGE);

        assert!(matches!(refused, Err(ScmError::UnknownRef(name)) if name == SIDE));
    }

    #[test]
    fn history_pages_through_the_walk() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        commit_all(&dir, &["one", "two", "three", "four", "five"]);
        let repo = Repo::discover(&dir).unwrap();
        let page = |offset, limit| {
            let page = repo.history(&HistorySource::Auto, offset, limit).unwrap();
            let listed: Vec<String> = page.commits.into_iter().map(|c| c.commit.summary).collect();
            (listed, page.next)
        };

        assert_eq!(page(1, 2), (vec!["four".into(), "three".into()], Some(3)));
        assert_eq!(page(4, 2), (vec!["one".into()], None));
        assert_eq!(page(PAGE, 2), (Vec::new(), None));
    }

    #[test]
    fn history_names_the_refs_on_each_commit() {
        let (_tmp, origin, clone) = cloned(&["first", "second"]);
        git(&origin, &["tag", "v1", "HEAD~1"]);
        git(&origin, &["tag", "-a", "v2", "-m", "release"]);
        git(&clone, &["fetch", "-q", "--tags"]);

        let page = Repo::discover(&clone)
            .unwrap()
            .history(&HistorySource::all(), 0, PAGE)
            .unwrap();

        let refs: Vec<Vec<Ref>> = page.commits.into_iter().map(|c| c.refs).collect();
        let named = |kind, name: &str| Ref {
            kind,
            name: name.to_owned(),
        };
        assert_eq!(
            refs,
            [
                vec![
                    named(RefKind::Head, MAIN),
                    named(RefKind::Remote, ORIGIN_MAIN),
                    named(RefKind::Tag, "v2"),
                ],
                vec![named(RefKind::Tag, "v1")],
            ],
            "{WRONG_REFS}"
        );
    }

    #[test]
    fn a_detached_head_is_marked_beside_the_branches() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        git(&clone, &["checkout", "-q", "--detach"]);

        let page = Repo::discover(&clone)
            .unwrap()
            .history(&HistorySource::Auto, 0, PAGE)
            .unwrap();

        assert_eq!(
            page.commits[0].refs,
            [
                Ref {
                    kind: RefKind::Head,
                    name: "HEAD".to_owned()
                },
                Ref {
                    kind: RefKind::Branch,
                    name: MAIN.to_owned()
                },
                Ref {
                    kind: RefKind::Remote,
                    name: ORIGIN_MAIN.to_owned()
                },
            ],
            "{WRONG_REFS}"
        );
    }

    /// The clone made two commits of its own and fetched one the origin made
    /// after it cloned.
    fn diverged() -> (TempDir, PathBuf, String, String) {
        let (tmp, origin, clone) = cloned(&["first", "second"]);
        let base = git(&origin, &["rev-parse", "HEAD"]);
        let theirs = commit_at(&origin, "theirs", TEST_SECONDS + 5);
        commit_at(&clone, "mine1", TEST_SECONDS + 10);
        commit_at(&clone, "mine2", TEST_SECONDS + 11);
        git(&clone, &["fetch", "-q"]);
        (tmp, clone, base, theirs)
    }

    #[test]
    fn the_upstream_counts_what_each_side_has_that_the_other_lacks() {
        let (_tmp, clone, base, theirs) = diverged();

        assert_eq!(
            Repo::discover(&clone).unwrap().upstream().unwrap(),
            Some(Upstream {
                name: ORIGIN_MAIN.to_owned(),
                tip: Some(theirs),
                ahead: 2,
                behind: 1,
                merge_base: Some(base),
            }),
            "{WRONG_UPSTREAM}"
        );
    }

    #[test_case(HistorySource::Auto, &["mine2", "mine1", "theirs", "second", "first"] ; "auto takes in the upstream")]
    #[test_case(HistorySource::Ref(MAIN.to_owned()), &["mine2", "mine1", "second", "first"] ; "the branch alone leaves it out")]
    fn the_automatic_history_follows_the_upstream_too(source: HistorySource, expected: &[&str]) {
        let (_tmp, clone, _, _) = diverged();
        assert_eq!(
            summaries(&Repo::discover(&clone).unwrap(), &source),
            expected,
            "{OUT_OF_ORDER}"
        );
    }

    #[test_case(HistorySource::Auto, &[
        RowKind::Outgoing,
        RowKind::Head,
        RowKind::Node,
        RowKind::Node,
        RowKind::Incoming,
        RowKind::Node,
        RowKind::Node,
    ] ; "auto shows the divergence")]
    #[test_case(HistorySource::all(), &[
        RowKind::Head,
        RowKind::Node,
        RowKind::Node,
        RowKind::Node,
        RowKind::Node,
    ] ; "all leaves it out")]
    fn the_graph_marks_where_the_branch_and_its_upstream_diverged(
        source: HistorySource,
        expected: &[RowKind],
    ) {
        let (_tmp, clone, _, _) = diverged();

        let page = Repo::discover(&clone)
            .unwrap()
            .graph(&source, 0, PAGE)
            .unwrap();

        let kinds: Vec<RowKind> = page.layout.rows.iter().map(|row| row.kind).collect();
        assert_eq!(kinds, expected, "{OUT_OF_ORDER}");
    }

    #[test]
    fn the_graph_ends_its_lanes_at_a_shallow_edge() {
        let tmp = TempDir::new().unwrap();
        let origin = git_repo(tmp.path(), ORIGIN);
        commit_all(&origin, &["one", "two", "three"]);
        let url = format!("file://{}", origin.display());
        git(tmp.path(), &["clone", "-q", "--depth", "1", &url, CLONE]);

        let page = Repo::discover(&tmp.path().join(CLONE))
            .unwrap()
            .graph(&HistorySource::all(), 0, PAGE)
            .unwrap();

        assert_eq!(page.history.commits.len(), 1, "{OUT_OF_ORDER}");
        assert!(page.layout.rows[0].output.is_empty(), "{OUT_OF_ORDER}");
    }

    #[test]
    fn an_upstream_whose_branch_was_deleted_is_gone() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        git(&clone, &["update-ref", "-d", "refs/remotes/origin/main"]);

        assert_eq!(
            Repo::discover(&clone).unwrap().upstream().unwrap(),
            Some(Upstream {
                name: ORIGIN_MAIN.to_owned(),
                tip: None,
                ahead: 0,
                behind: 0,
                merge_base: None,
            }),
            "{WRONG_UPSTREAM}"
        );
    }

    #[test_case(&[] ; "a branch that tracks nothing")]
    #[test_case(&["checkout", "-q", "--detach"] ; "a detached head")]
    fn there_is_no_upstream_without_a_tracking_branch(args: &[&str]) {
        let (tmp, _origin, clone) = cloned(&["first"]);
        let dir = if args.is_empty() {
            tmp.path().join(ORIGIN)
        } else {
            git(&clone, args);
            clone
        };
        assert_eq!(
            Repo::discover(&dir).unwrap().upstream().unwrap(),
            None,
            "{WRONG_UPSTREAM}"
        );
    }

    #[test]
    fn a_shallow_clone_ends_its_history_at_the_edge() {
        let tmp = TempDir::new().unwrap();
        let origin = git_repo(tmp.path(), ORIGIN);
        commit_all(&origin, &["one", "two", "three", "four"]);
        let url = format!("file://{}", origin.display());
        git(tmp.path(), &["clone", "-q", "--depth", "2", &url, CLONE]);
        let repo = Repo::discover(&tmp.path().join(CLONE)).unwrap();

        assert_eq!(
            summaries(&repo, &HistorySource::all()),
            ["four", "three"],
            "{OUT_OF_ORDER}"
        );
        let upstream = repo.upstream().unwrap().expect("the clone tracks origin");
        assert_eq!(
            (upstream.ahead, upstream.behind),
            (0, 0),
            "{WRONG_UPSTREAM}"
        );
    }

    /// Two commits compared in a shallow clone are compared again once the clone was deepened or
    /// made again whole in the same place, never answered from the shallow history.
    #[test_case(&["fetch", "-q", "--unshallow"], false ; "deepened")]
    #[test_case(&["clone", "-q", "--no-single-branch"], true ; "cloned_again")]
    fn a_comparison_follows_where_the_history_ends(whole: &[&str], again: bool) {
        let tmp = TempDir::new().unwrap();
        let origin = git_repo(tmp.path(), ORIGIN);
        let ids = commit_all(&origin, &["one", "two", "three", "four"]);
        git(&origin, &["branch", SIDE, &ids[0]]);
        let url = format!("file://{}", origin.display());
        let shallow = [
            "clone",
            "-q",
            "--depth",
            "1",
            "--no-single-branch",
            &url,
            CLONE,
        ];
        git(tmp.path(), &shallow);
        let clone = tmp.path().join(CLONE);
        let apart = || {
            let range = Repo::discover(&clone)
                .unwrap()
                .compare_commits(&ids[0], &ids[3])
                .unwrap();
            (range.ahead, range.behind)
        };
        assert_eq!(apart(), (Some(1), Some(1)), "{WRONG_APART}");

        match again {
            true => {
                fs::remove_dir_all(&clone).unwrap();
                git(tmp.path(), &[whole, &[url.as_str(), CLONE]].concat());
            }
            false => {
                git(&clone, whole);
            }
        }

        assert_eq!(apart(), (Some(3), Some(0)), "{WRONG_APART}");
    }

    #[test]
    fn a_commit_at_a_shallow_edge_reads_as_adding_every_file() {
        let tmp = TempDir::new().unwrap();
        let origin = git_repo(tmp.path(), ORIGIN);
        fs::write(origin.join(TRACKED), "one\n").unwrap();
        git(&origin, &["add", TRACKED]);
        commit_all(&origin, &["one"]);
        fs::write(origin.join(TRACKED), "two\n").unwrap();
        git(&origin, &["add", TRACKED]);
        let edge = commit_all(&origin, &["two"]).remove(0);
        let url = format!("file://{}", origin.display());
        git(tmp.path(), &["clone", "-q", "--depth", "1", &url, CLONE]);
        let repo = Repo::discover(&tmp.path().join(CLONE)).unwrap();

        let listed = repo.commit_files(&edge).unwrap();

        let touched: Vec<(&str, GitMark)> = listed
            .files
            .iter()
            .map(|file| (file.relative.as_str(), file.mark))
            .collect();
        assert_eq!(touched, [(TRACKED, GitMark::Added)], "{WRONG_SIDE}");
        let (old, new) = repo.commit_sides(&edge, TRACKED, None).unwrap();
        assert_eq!((old.as_str(), new.as_str()), ("", "two\n"), "{WRONG_SIDE}");
    }

    #[test_case(Some(2), true, &[false, true] ; "a shallow clone marks its edge")]
    #[test_case(None, false, &[false, false, false] ; "a full clone has no edge")]
    fn the_history_marks_where_a_shallow_clone_ends(
        depth: Option<u32>,
        shallow: bool,
        boundaries: &[bool],
    ) {
        let tmp = TempDir::new().unwrap();
        let origin = git_repo(tmp.path(), ORIGIN);
        commit_all(&origin, &["one", "two", "three"]);
        let url = format!("file://{}", origin.display());
        let depth = depth.map(|depth| depth.to_string());
        let mut clone = vec!["clone", "-q", &url, CLONE];
        if let Some(depth) = &depth {
            clone.extend(["--depth", depth]);
        }
        git(tmp.path(), &clone);
        let repo = Repo::discover(&tmp.path().join(CLONE)).unwrap();

        let page = repo.graph(&HistorySource::all(), 0, PAGE).unwrap().history;

        assert_eq!(page.shallow, shallow, "{WRONG_EDGE}");
        assert_eq!(repo.shallow().unwrap(), shallow, "{WRONG_EDGE}");
        let marked: Vec<bool> = page.commits.iter().map(|commit| commit.boundary).collect();
        assert_eq!(marked, boundaries, "{WRONG_EDGE}");
    }

    #[test]
    fn the_refs_list_every_branch_remote_and_tag() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        git(&clone, &["branch", SIDE]);
        git(&clone, &["tag", "v1"]);
        let head = git(&clone, &["rev-parse", "HEAD"]);
        let at_head = |name: &str| RefTarget {
            name: name.to_owned(),
            target: head.clone(),
        };

        let refs = Repo::discover(&clone).unwrap().refs().unwrap();

        assert_eq!(
            refs.branches,
            [at_head(MAIN), at_head(SIDE)],
            "{WRONG_REFS}"
        );
        assert_eq!(refs.remotes, [at_head(ORIGIN_MAIN)], "{WRONG_REFS}");
        assert_eq!(refs.tags, [at_head("v1")], "{WRONG_REFS}");
        assert_eq!(refs.current.as_deref(), Some(MAIN), "{WRONG_REFS}");
    }

    #[test]
    fn the_named_refs_list_only_the_refs_of_those_names() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        git(&clone, &["branch", SIDE]);
        git(&clone, &["tag", SIDE]);
        git(&clone, &["tag", "v1"]);
        let head = git(&clone, &["rev-parse", "HEAD"]);
        let at_head = |kind, name: &str| NamedRef {
            kind,
            name: name.to_owned(),
            commit: Some(head.clone()),
        };

        let missed = clone.join(".git").join(MISSED_LOOKUP).join(TAG_PREFIX);
        fs::create_dir_all(&missed).unwrap();
        fs::write(missed.join(LOCAL), format!("{head}\n")).unwrap();
        let symbolic = format!("{ORIGIN}/{HEAD}");

        let refs = Repo::discover(&clone)
            .unwrap()
            .refs_named([SIDE, ORIGIN_MAIN, SIDE, &symbolic, LOCAL])
            .unwrap();

        assert_eq!(
            refs.found,
            [
                at_head(RefKind::Branch, SIDE),
                at_head(RefKind::Remote, ORIGIN_MAIN),
                at_head(RefKind::Tag, SIDE)
            ],
            "{WRONG_REFS}"
        );
        assert_eq!(refs.current.as_deref(), Some(MAIN), "{WRONG_REFS}");
    }

    #[test]
    fn a_named_ref_reads_beside_a_ref_that_does_not() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        git(&clone, &["tag", SIDE]);
        fs::write(clone.join(".git").join(UNREADABLE_REF), "not a ref\n").unwrap();
        let repo = Repo::discover(&clone).unwrap();

        let refs = repo.refs_named([SIDE]).unwrap();

        assert!(repo.refs().is_err(), "{WRONG_REFS}");
        let named: Vec<(RefKind, &str)> = refs
            .found
            .iter()
            .map(|found| (found.kind, found.name.as_str()))
            .collect();
        assert_eq!(named, [(RefKind::Tag, SIDE)], "{WRONG_REFS}");
    }

    #[test]
    fn a_named_ref_listed_past_one_answer_of_refs_is_found() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        let head = git(&clone, &["rev-parse", "HEAD"]);
        let packed: String = (0..=MAX_LISTED_REFS)
            .map(|index| format!("{head} refs/tags/{}\n", numbered_tag(index)))
            .collect();
        fs::write(clone.join(".git").join(PACKED_REFS), packed).unwrap();
        let last = numbered_tag(MAX_LISTED_REFS);

        let refs = Repo::discover(&clone)
            .unwrap()
            .refs_named([last.as_str()])
            .unwrap();

        let expected = NamedRef {
            kind: RefKind::Tag,
            name: last,
            commit: Some(head),
        };
        assert_eq!(refs.found, [expected], "{WRONG_REFS}");
    }

    #[test]
    fn a_named_tag_at_a_blob_is_found_at_no_commit() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        fs::write(clone.join(ADDED_FILE), SUBJECT).unwrap();
        let blob = git(&clone, &["hash-object", "-w", ADDED_FILE]);
        git(&clone, &["tag", SIDE, &blob]);

        let refs = Repo::discover(&clone).unwrap().refs_named([SIDE]).unwrap();

        let expected = NamedRef {
            kind: RefKind::Tag,
            name: SIDE.to_owned(),
            commit: None,
        };
        assert_eq!(refs.found, [expected], "{WRONG_REFS}");
        assert_eq!(refs.commit(SIDE), None, "{WRONG_REFS}");
    }

    /// A name longer than any file a loose ref is stored in names no ref, as git reads it.
    #[test]
    fn a_name_longer_than_a_ref_file_names_no_ref() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        let name = "a".repeat(LONGER_THAN_A_FILE_NAME);

        let refs = Repo::discover(&clone)
            .unwrap()
            .refs_named([name.as_str()])
            .unwrap();

        assert_eq!(refs.found, [], "{WRONG_REFS}");
    }

    fn numbered_tag(index: usize) -> String {
        format!("t{index:05}")
    }

    #[test]
    fn the_default_branch_is_what_the_remote_head_names() {
        let (_tmp, _origin, clone) = cloned(&["first"]);
        git(&clone, &["config", "init.defaultBranch", SIDE]);
        git(&clone, &["branch", SIDE]);
        let states = Repo::discover(&clone).unwrap().branch_states().unwrap();
        assert_eq!(
            states.default.map(|default| default.name).as_deref(),
            Some(ORIGIN_MAIN),
            "{WRONG_DEFAULT}"
        );
    }

    #[test]
    fn a_branch_tracking_a_remote_without_a_head_takes_the_default_remotes() {
        let (tmp, _origin, clone) = cloned(&["first"]);
        let url = format!("file://{}", tmp.path().join(ORIGIN).display());
        git(&clone, &["remote", "add", FORK, &url]);
        git(
            &clone,
            &[
                "config",
                &format!("remote.{FORK}.followRemoteHEAD"),
                "never",
            ],
        );
        git(&clone, &["fetch", "-q", FORK]);
        git(
            &clone,
            &["switch", "-q", "-c", SIDE, &format!("{FORK}/{MAIN}")],
        );
        let states = Repo::discover(&clone).unwrap().branch_states().unwrap();
        assert_eq!(
            states.default.map(|default| default.name).as_deref(),
            Some(ORIGIN_MAIN),
            "{WRONG_DEFAULT}"
        );
    }

    #[test_case(TRUNK, Some(TRUNK), Some(TRUNK) ; "the configured default branch")]
    #[test_case(MASTER, None, Some(MASTER) ; "master when nothing names one")]
    #[test_case(SCRATCH, Some(TRUNK), None ; "none when the configured branch is missing")]
    fn the_default_branch_falls_back_to_the_config_then_main_or_master(
        branch: &str,
        configured: Option<&str>,
        expected: Option<&str>,
    ) {
        let tmp = TempDir::new().unwrap();
        git(tmp.path(), &["init", "-q", "-b", branch]);
        if let Some(name) = configured {
            git(tmp.path(), &["config", "init.defaultBranch", name]);
        }
        commit_at(tmp.path(), "first", TEST_SECONDS);
        let states = Repo::discover(tmp.path()).unwrap().branch_states().unwrap();
        assert_eq!(
            states.default.map(|default| default.name).as_deref(),
            expected,
            "{WRONG_DEFAULT}"
        );
    }

    #[test_case("refs/heads/*", "refs/remotes/origin/*", "refs/remotes/origin/a/b", Some("refs/heads/a/b") ; "default")]
    #[test_case("refs/heads/*", "refs/remotes/origin/team/*", "refs/remotes/origin/team/x", Some("refs/heads/x") ; "nested")]
    #[test_case("refs/pull/*/head", "refs/remotes/origin/pr/*", "refs/remotes/origin/pr/7", Some("refs/pull/7/head") ; "suffix")]
    #[test_case("refs/heads/main", "refs/remotes/origin/main", "refs/remotes/origin/main", Some("refs/heads/main") ; "exact")]
    #[test_case("refs/heads/*", "refs/remotes/origin/*", "refs/remotes/fork/x", None ; "other_remote")]
    #[test_case("refs/heads/*", "refs/remotes/origin/*", "refs/remotes/origin/", None ; "empty_match")]
    fn a_tracking_ref_maps_back_through_its_refspec(
        source: &str,
        destination: &str,
        tracking: &str,
        expected: Option<&str>,
    ) {
        assert_eq!(mirrored(source, destination, tracking).as_deref(), expected);
    }

    /// A clone whose `origin/main` moved past where the clone branched off,
    /// with branches in every state against it.
    fn branch_states() -> HashMap<String, BranchState> {
        let (_tmp, origin, clone) = cloned(&["first"]);
        git(&origin, &["switch", "-q", "-c", TOPIC]);
        commit_at(&origin, "topic work", TEST_SECONDS + 1);
        git(&origin, &["switch", "-q", MAIN]);
        commit_at(&origin, "second", TEST_SECONDS + 2);
        git(&clone, &["branch", MERGED]);
        git(&clone, &["switch", "-q", "-c", FEATURE]);
        commit_all(&clone, &["feature one", "feature two"]);
        git(&clone, &["switch", "-q", "--orphan", ORPHAN]);
        commit_at(&clone, "lone root", TEST_SECONDS);
        git(&clone, &["switch", "-q", MAIN]);
        git(&clone, &["fetch", "-q"]);
        git(&clone, &["branch", FRESH, ORIGIN_MAIN]);
        git(&clone, &["switch", "-q", "-c", TRACKER, ORIGIN_MAIN]);
        commit_at(&clone, "tracker work", TEST_SECONDS + 3);
        git(&clone, &["switch", "-q", MAIN]);
        git(&clone, &["branch", GONE]);
        git(&clone, &["config", "branch.gone.remote", ORIGIN]);
        git(&clone, &["config", "branch.gone.merge", "refs/heads/gone"]);
        let states = Repo::discover(&clone).unwrap().branch_states().unwrap();
        assert_eq!(states.default.unwrap().name, ORIGIN_MAIN, "{WRONG_DEFAULT}");
        states
            .branches
            .into_iter()
            .map(|state| (state.name.clone(), state))
            .collect()
    }

    #[test_case(MAIN, RefKind::Branch, None ; "the default branch's local copy")]
    #[test_case(ORIGIN_MAIN, RefKind::Remote, None ; "the default branch")]
    #[test_case(FRESH, RefKind::Branch, None ; "a branch at the default branch's tip")]
    #[test_case(TRACKER, RefKind::Branch, Some(BaseState::Unmerged { ahead: 1 }) ; "a branch that tracks the default branch")]
    #[test_case(MERGED, RefKind::Branch, Some(BaseState::Merged) ; "a branch the default branch took in")]
    #[test_case(FEATURE, RefKind::Branch, Some(BaseState::Unmerged { ahead: 2 }) ; "a branch with commits of its own")]
    #[test_case(ORPHAN, RefKind::Branch, Some(BaseState::Orphaned) ; "a branch with no common history")]
    #[test_case("origin/topic", RefKind::Remote, Some(BaseState::Unmerged { ahead: 1 }) ; "a remote branch")]
    fn each_branch_stands_against_the_default_branch(
        name: &str,
        kind: RefKind,
        base: Option<BaseState>,
    ) {
        let state = &branch_states()[name];
        assert_eq!((state.kind, state.base), (kind, base), "{WRONG_BASE}");
    }

    #[test_case(MAIN, Some((ORIGIN_MAIN, 0, 1)) ; "a branch behind its upstream")]
    #[test_case(GONE, None ; "a branch whose upstream is gone")]
    #[test_case(FEATURE, None ; "a branch that tracks nothing")]
    #[test_case(ORIGIN_MAIN, None ; "a remote branch")]
    fn local_branches_count_against_their_upstream(
        name: &str,
        expected: Option<(&str, usize, usize)>,
    ) {
        let state = &branch_states()[name];
        let upstream = state
            .upstream
            .as_ref()
            .map(|upstream| (upstream.name.as_str(), upstream.ahead, upstream.behind));
        assert_eq!(upstream, expected, "{WRONG_UPSTREAM}");
    }

    #[test]
    fn a_comparison_counts_what_each_side_alone_reaches_within_its_budget() {
        let tmp = TempDir::new().unwrap();
        let workdir = git_repo(tmp.path(), LOCAL);
        let ids = commit_all(&workdir, &["one", "two", "three", "four"]);
        git(&workdir, &["switch", "-q", "-c", SIDE, &ids[1]]);
        let side = commit_at(&workdir, "side", TEST_SECONDS + 10);
        let open = gix::open(&workdir).unwrap();
        let id = |hex: &str| hex.parse().unwrap();
        let compare = |key: &str, budget: usize| {
            Comparison::new(
                lineage_of(&open, tmp.path().join(key)).unwrap(),
                open.revision_graph(None),
                budget,
            )
            .of(id(&ids[3]), id(&side))
            .unwrap()
        };

        let apart = Apart {
            left: 2,
            right: 1,
            shared: true,
        };
        assert_eq!(
            compare("ample", COMPARE_BUDGET),
            Some(apart),
            "{WRONG_APART}"
        );
        assert_eq!(compare("short", 2), None, "{WRONG_APART}");
    }

    #[test]
    fn branches_merged_among_commits_of_one_second_count_nothing_of_their_own() {
        let tmp = TempDir::new().unwrap();
        for variant in 0..MERGED_VARIANTS {
            let workdir = git_repo(tmp.path(), &format!("{LOCAL}-{variant}"));
            let write = |file: &str, message: &str| {
                fs::write(workdir.join(file), format!("{variant} {message}")).unwrap();
                git(&workdir, &["add", "."]);
                git(&workdir, &["commit", "-q", "-m", message]);
            };
            write("a", "one");
            write("b", "two");
            git(&workdir, &["switch", "-q", "-c", SIDE]);
            write("side", "side one");
            write("side", "side two");
            let tip = git(&workdir, &["rev-parse", "HEAD"]).parse().unwrap();
            git(&workdir, &["switch", "-q", MAIN]);
            write("c", "three");
            git(&workdir, &["merge", "-q", "--no-ff", SIDE, "-m", "merge"]);
            let merge = git(&workdir, &["rev-parse", "HEAD"]).parse().unwrap();
            let open = gix::open(&workdir).unwrap();
            let lineage = lineage_of(&open, workdir.clone()).unwrap();
            let apart = Comparison::new(lineage, open.revision_graph(None), COMPARE_BUDGET)
                .of(tip, merge)
                .unwrap();

            assert_eq!(apart.map(|apart| apart.left), Some(0), "{WRONG_APART}");
        }
    }

    #[test]
    fn commit_files_count_the_lines_of_text_and_not_of_binaries() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        fs::write(dir.join("text.txt"), "a\nb\nc\n").unwrap();
        git(&dir, &["add", "-A"]);
        commit_at(&dir, "first", TEST_SECONDS);
        fs::write(dir.join("text.txt"), "a\nB\nc\nd\n").unwrap();
        fs::write(dir.join("blob.bin"), [0_u8, 1, 2, 0]).unwrap();
        git(&dir, &["add", "-A"]);
        let id = commit_at(&dir, "second", TEST_SECONDS + 1);

        let listed = Repo::discover(&dir).unwrap().commit_files(&id).unwrap();

        let stats: Vec<(&str, Option<LineStats>)> = listed
            .files
            .iter()
            .map(|file| (file.relative.as_str(), file.stats.clone()))
            .collect();
        assert_eq!(
            stats,
            [
                ("blob.bin", None),
                (
                    "text.txt",
                    Some(LineStats {
                        additions: 2,
                        deletions: 1
                    })
                ),
            ],
            "{WRONG_STATS}"
        );
    }

    #[test]
    fn commit_files_keep_the_first_paths_at_the_cap_and_count_the_rest() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        let modified: Vec<String> = (0..=COMMIT_DIFF_FILES)
            .map(|index| format!("modified-{index:04}.txt"))
            .collect();
        let write_all = |content: &str| {
            for path in &modified {
                fs::write(dir.join(path), content).unwrap();
            }
            git(&dir, &["add", "-A"]);
        };
        fs::write(dir.join(MOVED_FROM), "moved whole\n").unwrap();
        write_all("before\n");
        commit_at(&dir, "first", TEST_SECONDS);
        fs::write(dir.join(ADDED_FILE), "new\n").unwrap();
        git(&dir, &["mv", MOVED_FROM, MOVED_TO]);
        write_all("after\n");
        let id = commit_at(&dir, "second", TEST_SECONDS + 1);

        let listed = Repo::discover(&dir).unwrap().commit_files(&id).unwrap();

        let kept: Vec<&str> = listed
            .files
            .iter()
            .map(|file| file.relative.as_str())
            .collect();
        let first: Vec<&str> = [MOVED_TO, ADDED_FILE]
            .into_iter()
            .chain(modified.iter().map(String::as_str))
            .take(COMMIT_DIFF_FILES)
            .collect();
        assert_eq!(kept, first, "{NOT_LISTED}");
        assert_eq!(
            listed.files[0].from.as_deref(),
            Some(MOVED_FROM),
            "{NOT_LISTED}"
        );
        assert_eq!(listed.total, modified.len() + 2, "{NOT_LISTED}");
        assert!(listed.truncated, "{NOT_LISTED}");
    }

    #[test]
    fn the_stash_lists_newest_first_with_branch_and_message() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        fs::write(dir.join(STASHED), "one\n").unwrap();
        git(&dir, &["add", "-A"]);
        let head = commit_at(&dir, SUBJECT, TEST_SECONDS);
        fs::write(dir.join(STASHED), "two\n").unwrap();
        git(&dir, &["stash", "push", "-q", "-m", STASH_MESSAGE]);
        fs::write(dir.join(STASHED), "three\n").unwrap();
        git(&dir, &["stash", "push", "-q"]);
        git(&dir, &["checkout", "-q", "--detach"]);
        fs::write(dir.join(STASHED), "four\n").unwrap();
        git(&dir, &["stash", "push", "-q", "-m", STASH_MESSAGE]);

        let stashes = Repo::discover(&dir).unwrap().stashes().unwrap();

        let listed: Vec<(usize, &str, Option<&str>)> = stashes
            .iter()
            .map(|stash| (stash.index, stash.message.as_str(), stash.branch.as_deref()))
            .collect();
        let named = format!("{} {SUBJECT}", &head[..ID_LENGTH]);
        assert_eq!(
            listed,
            [
                (0, STASH_MESSAGE, None),
                (1, named.as_str(), Some(MAIN)),
                (2, STASH_MESSAGE, Some(MAIN)),
            ],
            "{WRONG_STASH}"
        );
        assert_eq!(
            stashes[0].id,
            git(&dir, &["rev-parse", "stash@{0}"]),
            "{WRONG_STASH}"
        );
    }

    #[test]
    fn a_repository_without_a_stash_lists_none() {
        let (_tmp, repo) = repository();
        assert_eq!(repo.stashes().unwrap(), [], "{WRONG_STASH}");
    }

    #[test_case("feature/one", true ; "nested")]
    #[test_case("-delete", false ; "an_option")]
    #[test_case("HEAD", false ; "head")]
    #[test_case("two..dots", false ; "a_range")]
    #[test_case("trailing.lock", false ; "a_lock_file")]
    #[test_case("with space", false ; "a_space")]
    #[test_case("", false ; "empty")]
    fn branch_names_are_validated_as_git_would(name: &str, valid: bool) {
        assert_eq!(super::valid_branch_name(name), valid, "{WRONG_NAME}");
    }

    #[test_case("v1.0", true ; "a_version")]
    #[test_case("-v1", false ; "an_option")]
    #[test_case("v1~", false ; "a_revision_suffix")]
    fn tag_names_are_validated_as_git_would(name: &str, valid: bool) {
        assert_eq!(super::valid_tag_name(name), valid, "{WRONG_NAME}");
    }

    #[test]
    fn a_commit_is_read_by_abbreviated_id_and_an_unknown_one_is_named() {
        let (_tmp, _origin, clone) = cloned(&[SUBJECT]);
        let repo = Repo::discover(&clone).unwrap();
        let head = repo.head_commit().unwrap().expect("a commit");

        assert_eq!(repo.commit(&head.id[..ID_LENGTH]).unwrap(), head);
        assert!(matches!(
            repo.commit(&"f".repeat(ID_LENGTH)),
            Err(ScmError::UnknownCommit(_))
        ));
        assert_eq!(repo.remote_names().unwrap(), [ORIGIN]);
        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(MAIN));
    }

    #[test_case(&[], None, None; "no_remote")]
    #[test_case(&[MIRROR], None, Some(MIRROR_PAGE); "the_only_remote")]
    #[test_case(&[MIRROR, ORIGIN], None, Some(ORIGIN_PAGE); "origin_among_several")]
    #[test_case(&[MIRROR, ORIGIN], Some(MIRROR), Some(MIRROR_PAGE); "the_tracked_remote")]
    #[test_case(&[MIRROR, FORK], None, None; "several_without_origin")]
    #[test_case(&[LOCAL], None, None; "a_local_path")]
    fn commits_link_to_the_remote_the_branch_tracks(
        remotes: &[&str],
        tracked: Option<&str>,
        page: Option<&str>,
    ) {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        for remote in remotes {
            git(&dir, &["remote", "add", remote, &remote_url(remote)]);
        }
        if let Some(remote) = tracked {
            git(&dir, &["config", &format!("branch.{MAIN}.remote"), remote]);
        }
        let web = Repo::discover(&dir).unwrap().web_remote().unwrap();
        assert_eq!(
            web.map(|web| web.commit_url(SUBJECT)),
            page.map(|page| format!("{page}{SUBJECT}")),
            "{WRONG_REMOTE}"
        );
    }

    #[test]
    fn the_tracked_remote_leads_every_remote_with_a_page() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        for remote in [FORK, MIRROR, LOCAL] {
            git(&dir, &["remote", "add", remote, &remote_url(remote)]);
        }
        git(&dir, &["config", &format!("branch.{MAIN}.remote"), MIRROR]);
        git(&dir, &["config", "url./srv/git/.insteadOf", "git@"]);

        let remotes = Repo::discover(&dir).unwrap().web_remotes().unwrap();

        let listed: Vec<_> = remotes
            .iter()
            .map(|remote| (remote.name.as_str(), remote.web.commit_url(SUBJECT)))
            .collect();
        assert_eq!(
            listed,
            [
                (MIRROR, format!("{MIRROR_PAGE}{SUBJECT}")),
                (FORK, format!("{FORK_PAGE}{SUBJECT}")),
            ],
            "{WRONG_REMOTE}"
        );
    }

    /// A loose ref far past any a branch holds, which reading would take whole.
    const OVERSIZED_REF_BYTES: u64 = 256 * 1024 * 1024;
    #[cfg(unix)]
    const MKFIFO: &str = "mkfifo";

    #[cfg(unix)]
    fn fifo(path: &Path) {
        let made = Command::new(MKFIFO).arg(path).status().unwrap();
        assert!(made.success(), "{made}");
    }

    fn oversized(path: &Path) {
        fs::File::create(path)
            .unwrap()
            .set_len(OVERSIZED_REF_BYTES)
            .unwrap();
    }

    #[cfg_attr(unix, test_case(fifo ; "a_fifo"))]
    #[test_case(oversized ; "oversized")]
    fn the_tracked_remote_is_found_without_reading_the_branch_ref(plant: fn(&Path)) {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        for remote in [ORIGIN, MIRROR] {
            git(&dir, &["remote", "add", remote, &remote_url(remote)]);
        }
        git(&dir, &["config", &format!("branch.{MAIN}.remote"), MIRROR]);
        let heads = dir.join(".git/refs/heads");
        fs::create_dir_all(&heads).unwrap();
        plant(&heads.join(MAIN));
        let repo = Repo::discover(&dir).unwrap();

        let web = repo.web_remote().unwrap();
        let remotes = repo.web_remotes().unwrap();

        assert_eq!(
            web.map(|web| web.commit_url(SUBJECT)),
            Some(format!("{MIRROR_PAGE}{SUBJECT}")),
            "{WRONG_REMOTE}"
        );
        assert_eq!(
            remotes.first().map(|remote| remote.name.as_str()),
            Some(MIRROR),
            "{WRONG_REMOTE}"
        );
    }

    fn remote_url(remote: &str) -> String {
        match remote {
            LOCAL => format!("/srv/git/{remote}.git"),
            _ => format!("git@{remote}.example.com:team/repo.git"),
        }
    }

    #[test]
    fn an_empty_repository_has_no_head_commit() {
        let tmp = TempDir::new().unwrap();
        let dir = git_repo(tmp.path(), MAIN);
        let repo = Repo::discover(&dir).unwrap();
        assert_eq!(repo.head_commit().unwrap(), None);
        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(MAIN));
    }

    #[test]
    fn the_workdir_is_the_root_of_the_repository() {
        let (tmp, repo) = repository();
        assert_eq!(
            repo.workdir().canonicalize().unwrap(),
            Path::new(tmp.path()).canonicalize().unwrap()
        );
    }

    #[test_case("*.dat binary", "data/blob.dat", true; "binary_attribute")]
    #[test_case("*.dat -diff", "blob.dat", true; "diff_unset")]
    #[test_case("*.dat diff=hex", "blob.dat", false; "diff_driver")]
    #[test_case("*.dat binary", "notes.txt", false; "other_path")]
    #[test_case("", "blob.dat", false; "no_attributes")]
    fn gitattributes_decide_whether_a_path_diffs_as_text(
        attributes: &str,
        path: &str,
        unset: bool,
    ) {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(".gitattributes"), attributes).unwrap();
        assert_eq!(repo.diff_unset(path).unwrap(), unset);
    }
}
