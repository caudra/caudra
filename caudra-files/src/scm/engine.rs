//! The git engine: every read that loads a repository's objects runs in a short-lived child
//! process, `caudra __git-engine`, under the time limit and memory cap of its job's [`Class`]. An
//! object whose rebuild takes without bound ends that process, and the process that asked refuses
//! the read with the limit it passed.
//!
//! The engine opens the repository by the worktree the asking process found, never by
//! discovery, and refuses a repository whose git directory or worktree differs from the one the
//! asking process checked, or whose object stores differ from those it approved, where it
//! approved them.

mod flights;

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
#[cfg(debug_assertions)]
use std::env;
#[cfg(all(debug_assertions, target_os = "linux"))]
use std::fs;
#[cfg(debug_assertions)]
use std::hint;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
#[cfg(debug_assertions)]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use caudra_diff::{Merge, MergeRegion, merge3};
use caudra_engine::frame::{Layout, MAGIC_START};
use caudra_engine::{
    self as engine, EngineError, EngineProcess, MEBIBYTE, Slot, Slots, Spec, process,
};
use gix::hash::Kind as HashKind;
use gix::index::entry::{Mode, Stage};
use gix::{ObjectId, Repository};
use serde::{Deserialize, Serialize};

pub use caudra_engine::Limits;

use super::remote::WebRemote;
use super::repo::{
    BaseState, BlobSides, BranchStates, COMMIT_FILES, Change, Commit, CommitDetail, CommitFiles,
    CommitSummary, CompareRequest, Compared, ConflictKind, ConflictLabels, ConflictSides,
    ConflictStages, Diverged, FileLog, GraphPage, HISTORY_WALK_LIMIT, HistorySource, KnownApart,
    LINE_CUT, MAX_DIVERGENCE, MAX_GRAPH_PAGE_BYTES, MAX_PAGE_LINE_BYTES,
    MAX_REMEMBERED_COMPARISONS, Mergeability, NamedRefs, Operation, Ref, RefKind, Refs, Repo,
    Resolved, RevisionReader, ScmError, SideAt, Stash, Template, TemplatePaths, Upstream,
    blob_within, bounded_blob, commit_entry, detail_of, diverged_of, file_log_in, json_bytes,
    log_of, object_sources_of, read_error, remember, remembered, shorten,
};
use crate::fs::confined::{MAX_FILE_BYTES, MAX_GRAPH_BYTES};
use crate::fs::tree::GitMark;
use flights::Flights;

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__git-engine";
/// The engines this process runs at once, for every caller together.
pub const MAX_ENGINES: usize = 4;
/// The places among [`MAX_ENGINES`] only [`Class::Interactive`] jobs take, so a reader never
/// waits behind walks and merges alone.
const RESERVED_FOR_INTERACTIVE: usize = 1;
pub const INTERACTIVE_LIMITS: Limits = Limits {
    time: Duration::from_secs(30),
    memory: 1024 * MEBIBYTE,
};
pub const WALK_LIMITS: Limits = INTERACTIVE_LIMITS;
const MAX_ROOT_WALK: usize = 2_000_000;
/// The most commits one page of a graph walks to lay out.
pub const GRAPH_PAGE_LIMIT: usize = 200;
/// The most lanes a graph page lays out side by side: each runs to a commit, and a walk finds no
/// more than [`HISTORY_WALK_LIMIT`].
const MAX_GRAPH_LANES: usize = HISTORY_WALK_LIMIT;
/// The most branches, remote branches and tags one answer lists, or branches it compares; a
/// repository with more lists the first and says it left some out.
pub const MAX_LISTED_REFS: usize = 10_000;
/// The most bytes of JSON those names take in one answer.
const MAX_REFS_BYTES: usize = 4 * MEBIBYTE as usize;
/// The most stash entries one answer lists, the newest.
pub const MAX_LISTED_STASHES: usize = 1_000;
/// The most names one job of [`Engine::refs_named`] asks for: a branch and the one it starts at,
/// or a remote branch and the local branch of its name.
pub const MAX_NAMED_REFS: usize = 2;
/// The longest path Linux opens, so longer than the name of any loose ref.
const MAX_REF_PATH_BYTES: usize = 4096;
/// The most bytes the names of one job of [`Engine::refs_named`] take together.
const MAX_NAMED_REF_BYTES: usize = MAX_NAMED_REFS * MAX_REF_PATH_BYTES;
/// The rows a graph lays out besides its commits: one for what is incoming, one for what is
/// outgoing.
const MARKER_ROWS: usize = 2;
pub const MERGE_LIMITS: Limits = Limits {
    time: Duration::from_secs(60),
    memory: 2048 * MEBIBYTE,
};
/// How long an interactive job waits for a place before it is refused as busy.
const INTERACTIVE_WAIT: Duration = Duration::from_secs(10);
/// How long a status waits for a place before it is refused as busy: a watcher asks again on
/// the next change, so a poll skips its round rather than queue behind walks and merges.
const STATUS_WAIT: Duration = Duration::from_secs(2);
/// The threads a status checks tracked files for modification on. Their stacks count toward
/// the memory cap.
const STATUS_THREADS: usize = 2;
/// The most changes a status lists.
pub const MAX_STATUS_CHANGES: usize = 10_000;
/// The most bytes of the head a status's changes may take, as JSON at its longest, leaving room
/// for the rest of the answer.
const MAX_STATUS_BYTES: usize = MAX_HEAD_BYTES - MEBIBYTE as usize;
/// What a change takes of the head besides the text of its paths, field names included.
const CHANGE_FRAMING_BYTES: usize = 128;
/// What a quote or a backslash takes in a JSON string.
const JSON_ESCAPED_BYTES: usize = 2;
/// What a control character takes in a JSON string at most: `\u00XX`.
const JSON_CONTROL_BYTES: usize = 6;
/// The stack a job runs on. It counts toward the memory cap.
const STACK_BYTES: usize = 16 * 1024 * 1024;
const MAGIC: [u8; 4] = [MAGIC_START, b'G', b'I', b'T'];
/// The largest JSON head a frame carries: a status of 10,000 entries, or a page of commits.
const MAX_HEAD_BYTES: usize = 16 * 1024 * 1024;
const _: () = assert!(MAX_GRAPH_PAGE_BYTES + MEBIBYTE as usize <= MAX_HEAD_BYTES);
/// The most files one frame carries: a conflicted path's three sides, and their merge.
const MAX_FILES: u8 = 4;
/// The most bytes of files one frame carries: three sides and their merge, which holds no more
/// than all three, or one `.cgraph` graph, whichever is larger.
const MAX_FILES_BYTES: usize = if MAX_GRAPH_BYTES > 2 * 3 * MAX_FILE_BYTES {
    MAX_GRAPH_BYTES as usize
} else {
    2 * 3 * MAX_FILE_BYTES as usize
};
/// The most bytes of one file a write restores from git: all one frame carries.
pub const MAX_RESTORED_BYTES: u64 = MAX_FILES_BYTES as u64;
/// The most entries one job of [`Engine::entries`] asks for, so its request stays small however
/// many paths a write names.
pub const MAX_ENTRY_ASKS: usize = 1_000;
/// The most regions a conflicted path's merge answers with. Each takes under a hundred bytes of
/// the head, and the page that shows them holds every one.
pub const MAX_MERGE_REGIONS: usize = 50_000;
/// Where the engine runs, so no relative path it meets resolves against the asking process's
/// folder.
const WORKING_DIRECTORY: &str = "/";
/// What the engine keeps of this process's environment: where git finds the user's global
/// configuration, excludes and attributes. Every other `GIT_*` variable stays out.
#[cfg(not(windows))]
const KEPT_VARIABLES: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
];
#[cfg(windows)]
const KEPT_VARIABLES: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "USERPROFILE",
    "APPDATA",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
];
const ENGINE_NAME: &str = "the git engine";
const JOB_THREAD: &str = "git-engine";
const PANICKED: &str = "the git engine failed on this repository";
const MISMATCHED: &str = "the git engine answered another job than the one asked";
const MALFORMED: &str = "the git engine answered with a reply that does not hold together";
pub const REPOSITORY_CHANGED: &str =
    "the repository reads its objects from other places than when it was checked";
#[cfg(all(debug_assertions, target_os = "linux"))]
const OWN_DESCRIPTORS: &str = "/proc/self/fd";

static SLOTS: Slots = Slots::reserving(MAX_ENGINES, RESERVED_FOR_INTERACTIVE);
static FLIGHTS: Flights<StatusRead> = Flights::new();
#[cfg(debug_assertions)]
static STARTED_FROM: OnceLock<(PathBuf, Limits)> = OnceLock::new();

/// Has [`Engine::current`] run every job of this process in the engine of the `caudra` binary at
/// `binary`, held to `limits`, for tests that reach the engine through its callers. The first
/// call holds. Debug builds only.
#[cfg(debug_assertions)]
pub fn start_from(binary: PathBuf, limits: Limits) {
    STARTED_FROM.get_or_init(|| (binary, limits));
}

/// How many statuses took their place in this process. Debug builds only.
#[cfg(debug_assertions)]
pub fn statuses_begun() -> usize {
    flights::begun()
}

/// How many requests wait for a status of `repository`. Debug builds only.
#[cfg(debug_assertions)]
pub fn statuses_waiting(repository: &Checked) -> Result<usize, ScmError> {
    Ok(FLIGHTS.waiting(&canonical(&repository.git_dir)?))
}

/// What a job costs at most, which sets its limits and the places it may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Class {
    /// A read a person waits on: a file's sides, a commit's files.
    Interactive,
    /// A worktree's status, which a watcher asks for again on every change.
    Status,
    /// A walk through history: a graph, an overview, a comparison of branches.
    Walk,
    /// A merge computed to tell whether it conflicts, or to preview it.
    Merge,
}

impl Class {
    pub const fn limits(self) -> Limits {
        match self {
            Self::Interactive | Self::Status => INTERACTIVE_LIMITS,
            Self::Walk => WALK_LIMITS,
            Self::Merge => MERGE_LIMITS,
        }
    }

    /// A place for a job of this class held to `limits`: any place for an interactive job within
    /// [`INTERACTIVE_WAIT`], one past those reserved within [`STATUS_WAIT`] for a status, so
    /// statuses never keep a person's reads waiting, else one past those reserved within the
    /// job's time limit.
    fn place(self, limits: &Limits, stop: &dyn Fn() -> bool) -> Result<Slot<'static>, EngineError> {
        match self {
            Self::Interactive => SLOTS.take(INTERACTIVE_WAIT, stop),
            Self::Status => SLOTS.take_unreserved(STATUS_WAIT, stop),
            Self::Walk | Self::Merge => SLOTS.take_unreserved(limits.time, stop),
        }
    }
}

/// A repository as the asking process approved it: the git directory the engine opens, its
/// worktree, and every place it may read objects from, each canonical.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checked {
    git_dir: PathBuf,
    /// The git directory every worktree of the repository shares, which holds its objects.
    common_dir: PathBuf,
    workdir: Option<PathBuf>,
    /// `None` where the repository may read objects from wherever it reads them as a job starts.
    sources: Option<Vec<PathBuf>>,
}

impl Checked {
    pub fn workdir(&self) -> Option<&Path> {
        self.workdir.as_deref()
    }

    /// Every place the repository reads objects from: the git directory every worktree shares,
    /// its own object directory, then every alternate object directory it borrows from. `None`
    /// where they were not approved.
    pub fn object_sources(&self) -> Option<&[PathBuf]> {
        self.sources.as_deref()
    }

    /// `repo` as its worktree was approved, to read objects from wherever the repository reads
    /// them as each job starts. Reads none of the repository's files.
    pub fn worktree(repo: &Repo) -> Result<Self, ScmError> {
        Ok(Self {
            git_dir: repo.git_dir().to_path_buf(),
            common_dir: repo.common_dir()?,
            workdir: Some(canonical(repo.workdir())?),
            sources: None,
        })
    }

    /// `repo` as found, a bare one included, to read objects from wherever the repository reads
    /// them as each job starts. Reads none of the repository's files.
    pub fn found(repo: &gix::Repository) -> Result<Self, ScmError> {
        Ok(Self {
            git_dir: repo.git_dir().to_path_buf(),
            common_dir: canonical(repo.common_dir())?,
            workdir: repo.workdir().map(canonical).transpose()?,
            sources: None,
        })
    }

    /// The repository with a worktree that holds `folder`, as it stands now.
    #[expect(clippy::disallowed_methods, reason = "runs in the __git-engine worker")]
    fn holding(folder: &Path) -> Result<Self, ScmError> {
        let repo = workcell_git::discover(folder).map_err(read_error)?;
        let workdir = repo
            .workdir()
            .ok_or_else(|| ScmError::NotARepository(folder.to_path_buf()))?;
        Ok(Self {
            git_dir: repo.git_dir().to_path_buf(),
            common_dir: canonical(repo.common_dir())?,
            workdir: Some(canonical(workdir)?),
            sources: Some(object_sources_of(&repo)?),
        })
    }

    /// `repo` as approved to read objects from `approved` and nowhere else. Reads none of the
    /// repository's files, so no file there can stall or swell the asking process.
    fn of(repo: &Repo, approved: &[PathBuf]) -> Result<Self, ScmError> {
        Ok(Self {
            git_dir: repo.git_dir().to_path_buf(),
            common_dir: repo.common_dir()?,
            workdir: Some(canonical(repo.workdir())?),
            sources: Some(approved.to_vec()),
        })
    }

    /// The repository, opened through its checked worktree, its object stores loaded once and
    /// never looked up again, while its git directory, worktree and approved object stores are
    /// those checked. Opening by the worktree finds a git directory that names no worktree of
    /// its own, as `git init --separate-git-dir` leaves one.
    #[expect(clippy::disallowed_methods, reason = "runs in the __git-engine worker")]
    fn open(&self) -> Result<gix::Repository, ScmError> {
        let at = self.workdir.as_deref().unwrap_or(&self.git_dir);
        let mut repo = workcell_git::open(at).map_err(read_error)?;
        repo.objects.refresh_never();
        let git_dir_held = canonical(repo.git_dir())? == canonical(&self.git_dir)?;
        let workdir = repo.workdir().map(canonical).transpose()?;
        let sources_held = match &self.sources {
            Some(sources) => object_sources_of(&repo)? == *sources,
            None => true,
        };
        match git_dir_held && workdir == self.workdir && sources_held {
            true => Ok(repo),
            false => Err(ScmError::Read(REPOSITORY_CHANGED.to_owned())),
        }
    }

    /// [`Self::open`] as a [`Repo`], which opens the repository afresh for each read. Only for a
    /// repository whose object stores were not approved, as nothing pins them between reads.
    fn repo(&self) -> Result<Repo, ScmError> {
        Repo::at(&self.open()?).ok_or_else(|| ScmError::NotARepository(self.git_dir.clone()))
    }
}

/// The two sides of one path that a diff reads.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SidesOf {
    /// The index at `before`, the old side of the worktree's change, whose new side is on disk.
    Index { before: String },
    /// `HEAD` at `before`, and the index at `path`.
    Staged { before: String, path: String },
    /// Before and after the commit `revision`, at `path`, or before it at `from`.
    Commit {
        revision: String,
        path: String,
        from: Option<String>,
    },
    /// At `base` and at `head`, at `path`, or at `base` at `from`.
    Range {
        base: String,
        head: String,
        path: String,
        from: Option<String>,
    },
    /// One side of a comparison each.
    Compare { old: SideAt, new: SideAt },
    /// The change at `relative` as a status lists it: `HEAD` at `from`, or at `relative` without
    /// it, and the index, once `staged`, else the index, or `HEAD` while the path is conflicted,
    /// and the worktree's file.
    Change {
        relative: String,
        from: Option<String>,
        staged: bool,
    },
}

/// One file of merging the commit `head` into the commit `base`: read at `path`, or at `from` on
/// a side without `path`, with `labels` naming `base` and `head`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MergePreview {
    pub base: String,
    pub head: String,
    pub path: String,
    pub from: Option<String>,
    pub labels: ConflictLabels,
}

/// The refs of a repository, the branch the checked-out one tracks, and where each branch
/// stands, as a branch list shows them.
#[derive(Debug, Serialize, Deserialize)]
pub struct BranchesRead {
    pub refs: Refs,
    pub upstream: Option<Upstream>,
    pub states: BranchStates,
}

/// The newest commits of several repositories' checkouts, as [`Engine::logs`] reads them.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Logs {
    /// Newest first, each commit once per repository, under the first of its checkouts that has
    /// it.
    pub commits: Vec<Logged>,
    /// Each checkout whose history could not be read.
    pub unread: Vec<Unread>,
}

/// A commit of [`Logs`], under its repository and checkout by their places in the request.
#[derive(Debug, Serialize, Deserialize)]
pub struct Logged {
    pub repository: usize,
    pub checkout: usize,
    pub id: String,
    pub summary: String,
    pub author: String,
    /// Unix seconds, as git records them.
    pub committed: i64,
}

/// A checkout of [`Logs`] whose history could not be read, and why.
#[derive(Debug, Serialize, Deserialize)]
pub struct Unread {
    pub repository: usize,
    pub checkout: usize,
    pub error: String,
}

/// A commit as [`Engine::commit`] reads it.
#[derive(Debug, Serialize, Deserialize)]
pub struct CommitRead {
    pub commit: Commit,
    pub files: CommitFiles,
    /// The branches, remote branches and tags naming the commit.
    pub refs: Vec<Ref>,
    /// Whether the commit sits at a shallow clone's edge.
    pub boundary: bool,
}

/// A worktree's status as [`Engine::status`] reads it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusRead {
    /// At most [`MAX_STATUS_CHANGES`], staged first, each list by path.
    pub changes: Vec<Change>,
    /// Whether the status listed more changes than `changes` holds.
    pub truncated: bool,
    /// The branch `HEAD` names, or the commit it holds when detached.
    pub head: Option<String>,
    /// The page of the upstream's remote, else of the default remote.
    pub remote: Option<WebRemote>,
    /// The operation git stopped partway through.
    pub operation: Option<Operation>,
}

impl StatusRead {
    /// The status of `repo`, its changes cut to [`MAX_STATUS_CHANGES`] and to what fits the
    /// answer's head.
    fn of(repo: &Repo) -> Result<Self, ScmError> {
        let mut changes = repo.status_on(Some(STATUS_THREADS))?;
        Ok(Self {
            truncated: cut(&mut changes, MAX_STATUS_BYTES),
            changes,
            head: repo.head_label(),
            remote: repo.web_remote()?,
            operation: repo.operation()?,
        })
    }
}

/// What the whole status of a worktree holds, as a write checks it before it runs, however many
/// changes a status would list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// Whether a change is staged.
    pub staged: bool,
    /// Whether a tracked file changed, staged or not.
    pub tracked: bool,
    /// Whether a path is conflicted.
    pub conflicted: bool,
}

impl Pending {
    fn of(changes: &[Change]) -> Self {
        Self {
            staged: changes.iter().any(|change| change.staged),
            tracked: changes
                .iter()
                .any(|change| change.mark != GitMark::Untracked),
            conflicted: changes
                .iter()
                .any(|change| change.mark == GitMark::Conflicted),
        }
    }
}

/// Where a write reads the entry it starts from: `HEAD`, or a stage of the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryAt {
    Head,
    /// The index's own entry, of a path not conflicted.
    Index,
    /// Ours, of a conflicted path.
    Current,
    /// Theirs, of a conflicted path.
    Incoming,
}

/// An entry a write starts from, as [`Engine::entries`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: ObjectId,
    pub mode: Mode,
    /// The blob's bytes, when they were asked for.
    pub bytes: Option<Vec<u8>>,
}

/// An [`Entry`] as the engine answers it, its bytes among the frame's files.
#[derive(Debug, Serialize, Deserialize)]
struct Found {
    id: String,
    mode: u32,
}

/// Cuts `changes` to [`MAX_STATUS_CHANGES`] and to those whose JSON fits `bytes`. Answers
/// whether it cut any.
fn cut(changes: &mut Vec<Change>, bytes: usize) -> bool {
    let listed = changes.len();
    let mut taken = 0;
    let fitting = changes
        .iter()
        .take(MAX_STATUS_CHANGES)
        .take_while(|change| {
            taken += change_bytes(change);
            taken <= bytes
        })
        .count();
    changes.truncate(fitting);
    fitting < listed
}

/// The most bytes `change` takes as JSON.
fn change_bytes(change: &Change) -> usize {
    [
        Some(change.relative.as_str()),
        change.from.as_deref(),
        Some(change.path.to_string_lossy().as_ref()),
    ]
    .into_iter()
    .flatten()
    .map(json_text_bytes)
    .sum::<usize>()
        + CHANGE_FRAMING_BYTES
}

/// The most bytes `text` takes as a JSON string's contents: a quote or a backslash escaped by
/// another backslash, and a control character as `\u00XX`.
fn json_text_bytes(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' => JSON_ESCAPED_BYTES,
            0..0x20 => JSON_CONTROL_BYTES,
            _ => 1,
        })
        .sum()
}

/// A path's two sides as [`Engine::sides`] read them, `None` for a side without the file.
#[derive(Debug)]
pub struct Sides {
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
    /// Whether the repository's attributes keep the path out of text diffs, when asked.
    pub diff_unset: bool,
}

/// A conflicted path as [`Engine::conflict_sides`] and [`Engine::merge_preview`] read it.
#[derive(Debug)]
pub struct ConflictRead {
    pub sides: ConflictSides,
    /// How the sides merge as text, `None` unless they do.
    pub merge: Option<Merge>,
}

/// [`ConflictRead`] without the text of its stages and of their merge, which travel as files.
#[derive(Debug, Serialize, Deserialize)]
struct Conflict {
    kind: ConflictKind,
    stages: ConflictStages,
    labels: ConflictLabels,
    /// Which of base, current and incoming have text, in that order.
    texts: [bool; 3],
    /// The regions of the merge, whose text travels after the stages'.
    regions: Option<Vec<MergeRegion>>,
}

impl Conflict {
    /// `sides` as the engine answers them, merged as text where they merge: this, the text of
    /// each stage that has one, and the merge's.
    fn of(sides: ConflictSides) -> Result<(Self, Vec<Vec<u8>>), ScmError> {
        let merge = merged(&sides)?;
        let (texts, mut files) = files(
            [sides.base, sides.current, sides.incoming].map(|text| text.map(String::into_bytes)),
        );
        let regions = merge.map(|merge| {
            files.push(merge.auto_result.into_bytes());
            merge.regions
        });
        let conflict = Self {
            kind: sides.kind,
            stages: sides.stages,
            labels: sides.labels,
            texts,
            regions,
        };
        Ok((conflict, files))
    }

    /// The path again, with the text of each stage and of the merge from `files`.
    fn read(self, mut files: Vec<Vec<u8>>) -> Result<ConflictRead, ScmError> {
        let text = |file: Option<Vec<u8>>| {
            file.map(|bytes| String::from_utf8(bytes).map_err(|_| mismatched()))
                .transpose()
        };
        let merge = match self.regions {
            Some(regions) => Some(Merge {
                regions,
                auto_result: text(files.pop())?.ok_or_else(mismatched)?,
            }),
            None => None,
        };
        let [base, current, incoming] = placed(self.texts, files)?;
        let sides = ConflictSides {
            kind: self.kind,
            base: text(base)?,
            current: text(current)?,
            incoming: text(incoming)?,
            stages: self.stages,
            labels: self.labels,
        };
        Ok(ConflictRead { sides, merge })
    }
}

/// How `sides` merge as text, `None` unless both sides are text, refused past
/// [`MAX_MERGE_REGIONS`].
fn merged(sides: &ConflictSides) -> Result<Option<Merge>, ScmError> {
    let (true, Some(current), Some(incoming)) =
        (sides.kind.is_text(), &sides.current, &sides.incoming)
    else {
        return Ok(None);
    };
    let merge = merge3(sides.base.as_deref().unwrap_or_default(), current, incoming);
    match merge.regions.len() > MAX_MERGE_REGIONS {
        true => Err(ScmError::TooManyMergeRegions),
        false => Ok(Some(merge)),
    }
}

/// Which of `sides` are present, and the bytes of those that are, in order.
fn files<const N: usize>(sides: [Option<Vec<u8>>; N]) -> ([bool; N], Vec<Vec<u8>>) {
    let present = sides.each_ref().map(Option::is_some);
    (present, sides.into_iter().flatten().collect())
}

/// `files` back in the places `present` marks, the others `None`.
fn placed<const N: usize>(
    present: [bool; N],
    files: Vec<Vec<u8>>,
) -> Result<[Option<Vec<u8>>; N], ScmError> {
    if present.iter().filter(|&&present| present).count() != files.len() {
        return Err(mismatched());
    }
    let mut files = files.into_iter();
    Ok(present.map(|present| if present { files.next() } else { None }))
}

fn canonical(path: &Path) -> Result<PathBuf, ScmError> {
    path.canonicalize().map_err(read_error)
}

/// The git engine as [`caudra_engine`] runs it.
struct Git;

impl EngineProcess for Git {
    type Job = Job;
    type Answer = Answer;
    type Error = ScmError;

    const SPEC: Spec = Spec {
        command: ENGINE_COMMAND,
        name: ENGINE_NAME,
        thread: JOB_THREAD,
        limits: MERGE_LIMITS,
        stack_bytes: STACK_BYTES,
        environment: KEPT_VARIABLES,
        slots: &SLOTS,
        frame: Layout {
            magic: MAGIC,
            max_head_bytes: MAX_HEAD_BYTES,
            max_frame_bytes: MAX_HEAD_BYTES + MAX_FILES_BYTES,
            max_parts: MAX_FILES,
        },
        panicked: PANICKED,
    };

    fn limits(job: &Job) -> Limits {
        job.class().limits()
    }

    fn answer(job: Job, _: Vec<Vec<u8>>) -> engine::Response<Self> {
        answer(job)
    }
}

impl From<EngineError> for ScmError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TimeLimit(seconds) => Self::TimeLimit(seconds),
            EngineError::MemoryLimit(mebibytes) => Self::MemoryLimit(mebibytes),
            EngineError::Busy => Self::Busy,
            EngineError::Cancelled => Self::Cancelled,
            EngineError::Restart => Self::Restart,
            error @ (EngineError::TooLarge { .. }
            | EngineError::StackOverflow
            | EngineError::Failed(_)) => Self::Read(error.to_string()),
        }
    }
}

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    engine::run_if_asked::<Git>()
}

/// Where jobs run.
#[derive(Clone, Debug)]
pub enum Engine {
    /// A process of this binary's [`ENGINE_COMMAND`], held to its job's class's limits, once a
    /// place among the engines this process runs at once is free.
    Own,
    /// This process, for tests. Debug builds only.
    #[cfg(debug_assertions)]
    InProcess,
    /// A process of the [`ENGINE_COMMAND`] of the `caudra` binary at the path given, held to the
    /// limits given, for tests of the binary. It reads objects without gix's allocation limit, as
    /// gix 0.92 reads them, so only the engine's own limits bound it. Debug builds only.
    #[cfg(debug_assertions)]
    Binary(PathBuf, Limits),
    /// [`Self::Binary`] with its memory capped as on macOS, by the arena mimalloc reserves as the
    /// engine starts, in place of Linux's data limit. Debug builds on Linux only.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    Arena(PathBuf, Limits),
}

/// What the engine does.
#[derive(Debug, Serialize, Deserialize)]
enum Job {
    /// Nothing: what starting an engine costs.
    Noop,
    /// Names every place the repository at `git_dir` reads objects from, each canonical.
    Sources { git_dir: PathBuf },
    /// Finds the repository whose worktree holds `folder`.
    Locate { folder: PathBuf },
    /// Parentless commits reachable from this checkout's HEAD, or unknown.
    Roots { repository: Checked },
    /// Reads the blob `id`, refused past [`MAX_FILE_BYTES`]. Gives its bytes.
    Blob { repository: Checked, id: String },
    /// Reads the file at `relative` in the commit `revision` names exactly. Gives its bytes, or
    /// nothing when that commit has no such file.
    RevisionBytes {
        repository: Checked,
        revision: String,
        relative: String,
    },
    /// Reads the two sides `sides` names, and with `attributes`, whether the repository's
    /// attributes keep the path there out of text diffs. Gives each side present, old first.
    Sides {
        repository: Checked,
        sides: SidesOf,
        attributes: Option<String>,
    },
    /// Reads the commit `revision` names, every path it touched, the refs naming it, and whether
    /// it sits at a shallow clone's edge.
    Commit {
        repository: Checked,
        revision: String,
    },
    /// Lists every path that differs from `base` to `head`.
    Range {
        repository: Checked,
        base: String,
        head: String,
    },
    /// Compares the two sides `request` names.
    Compare {
        repository: Checked,
        request: CompareRequest,
    },
    /// Resolves each revision spec to the commit it names.
    Resolve {
        repository: Checked,
        revisions: Vec<String>,
    },
    /// Reads the change request templates the branch `base` holds.
    Templates {
        repository: Checked,
        base: String,
        files: Vec<String>,
        directories: Vec<String>,
        preferred: Option<String>,
    },
    /// Reads each stage of the conflicted path at `path`. Gives each stage's text present, in
    /// the order [`Conflict::texts`] tells.
    Conflict { repository: Checked, path: String },
    /// Tells how merging `head` into `base` would go.
    Mergeability {
        repository: Checked,
        base: String,
        head: String,
    },
    /// Reads one file as merging leaves it, as [`Self::Conflict`] gives one.
    MergePreview {
        repository: Checked,
        preview: MergePreview,
    },
    /// Reads the worktree's status, the branch `HEAD` names, the remote's page and the operation
    /// git stopped partway through.
    Status { repository: Checked },
    /// Tells what the worktree's whole status holds.
    Pending { repository: Checked },
    /// Reads the entry each of `asks` names, and with `limit`, its blob, refused past `limit`.
    /// Gives the blob of each entry found, in order, for as many entries as one frame carries.
    /// [`EntryAt::Head`] reads the commit `head`, the one `HEAD` named when the write began, and
    /// finds nothing without one.
    Entries {
        repository: Checked,
        head: Option<String>,
        asks: Vec<(EntryAt, String)>,
        limit: Option<u64>,
    },
    /// Lists the page from `offset` of at most `limit` commits `HEAD` reaches that wrote the file
    /// at `relative` new bytes.
    FileLog {
        repository: Checked,
        relative: String,
        offset: usize,
        limit: usize,
    },
    /// Reads one page, from `offset` and at most `limit` long, of the history `source` names,
    /// with its graph laid out.
    Graph {
        repository: Checked,
        source: HistorySource,
        offset: usize,
        limit: usize,
    },
    /// Lists every branch, remote branch and tag with the commit it names.
    Refs { repository: Checked },
    /// Lists the branches, remote branches and tags named one of `names`, with the commit each
    /// names.
    NamedRefs {
        repository: Checked,
        names: [Option<String>; MAX_NAMED_REFS],
    },
    /// Reads the branch the checked-out one tracks, and how far the two moved apart.
    Upstream { repository: Checked },
    /// Tells whether every commit of the local branch `branch` is in its upstream, or in `HEAD`.
    Merged { repository: Checked, branch: String },
    /// Reads the refs, the upstream, and where each branch stands, knowing the comparisons in
    /// `known`. Gives the comparisons it made that `known` lacked.
    Branches {
        repository: Checked,
        known: Vec<KnownApart>,
    },
    /// Lists the stash, newest first.
    Stashes { repository: Checked },
    /// Lists the newest `limit` commits on the `HEAD`s of the checkouts of the repositories, each
    /// commit once per repository.
    Logs {
        repositories: Vec<Vec<Checked>>,
        limit: usize,
    },
    /// Reads where `HEAD` stands against the ref `reference` names in full, each count stopping
    /// at `cap`.
    Diverged {
        repository: Checked,
        reference: String,
        cap: usize,
    },
    /// Lists the newest `limit` commits on `HEAD` of the repository holding `folder`, as a commit
    /// mention searches them.
    MentionLog { folder: PathBuf, limit: usize },
    /// Reads the commit `revision` names in the repository holding `folder`, as a commit mention
    /// shows it.
    Mention { folder: PathBuf, revision: String },
    /// Computes as a job of the class given until a limit ends it.
    #[cfg(debug_assertions)]
    Spin(Class),
    /// Tells the limits the engine holds itself to.
    #[cfg(debug_assertions)]
    Confined,
    /// Names the variables of the engine's environment.
    #[cfg(debug_assertions)]
    Environment,
    /// Names the engine's open file descriptors.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    Descriptors,
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    Done,
    Sources(Vec<PathBuf>),
    Located(Checked),
    Roots(Option<BTreeSet<String>>),
    /// Gives the blob's bytes.
    Blob,
    /// Gives the file's bytes, or nothing when the commit has no such file.
    Revision,
    /// Gives each side present, old first.
    Sides {
        present: [bool; 2],
        diff_unset: bool,
    },
    Commit(CommitRead),
    Files(CommitFiles),
    Compared(Compared),
    Resolved(Vec<Resolved>),
    Templates(Vec<Template>),
    /// Gives each stage's text present, in the order [`Conflict::texts`] tells.
    Conflict(Option<Conflict>),
    Mergeability(Mergeability),
    Status(StatusRead),
    Pending(Pending),
    /// Gives the blob of each entry found when they were asked for, in order.
    Entries(Vec<Option<Found>>),
    FileLog(FileLog),
    Graph(GraphPage),
    Refs(Refs),
    NamedRefs(NamedRefs),
    Upstream(Option<Upstream>),
    Merged(bool),
    Branches {
        read: BranchesRead,
        learned: Vec<KnownApart>,
    },
    Stashes(Vec<Stash>),
    Logs(Logs),
    Diverged(Option<Diverged>),
    MentionLog(Vec<CommitSummary>),
    Mention(CommitDetail),
    #[cfg(debug_assertions)]
    Names(Vec<String>),
    #[cfg(debug_assertions)]
    Confined(Option<Limits>),
}

impl Job {
    fn class(&self) -> Class {
        match self {
            Self::Noop
            | Self::Sources { .. }
            | Self::Locate { .. }
            | Self::Blob { .. }
            | Self::RevisionBytes { .. }
            | Self::Sides { .. }
            | Self::Commit { .. }
            | Self::Range { .. }
            | Self::Compare { .. }
            | Self::Resolve { .. }
            | Self::Templates { .. }
            | Self::Conflict { .. }
            | Self::Pending { .. }
            | Self::Entries { .. } => Class::Interactive,
            Self::Status { .. } => Class::Status,
            Self::Mergeability { .. } | Self::MergePreview { .. } => Class::Merge,
            Self::Roots { .. }
            | Self::FileLog { .. }
            | Self::Graph { .. }
            | Self::Refs { .. }
            | Self::NamedRefs { .. }
            | Self::Stashes { .. }
            | Self::Upstream { .. }
            | Self::Merged { .. }
            | Self::Branches { .. }
            | Self::Logs { .. }
            | Self::Diverged { .. }
            | Self::MentionLog { .. }
            | Self::Mention { .. } => Class::Walk,
            #[cfg(debug_assertions)]
            Self::Spin(class) => *class,
            #[cfg(debug_assertions)]
            Self::Confined | Self::Environment => Class::Interactive,
            #[cfg(all(debug_assertions, target_os = "linux"))]
            Self::Descriptors => Class::Interactive,
        }
    }
}

type Response = Result<(Answer, Vec<Vec<u8>>), ScmError>;

impl Engine {
    /// Where this process runs jobs: in the engine's process, or where a test said, through
    /// [`start_from`] or in itself.
    pub fn current() -> Self {
        #[cfg(debug_assertions)]
        {
            if let Some((binary, limits)) = STARTED_FROM.get() {
                return Self::Binary(binary.clone(), limits.clone());
            }
            if cfg!(test) || engine::in_process() {
                return Self::InProcess;
            }
        }
        Self::Own
    }

    pub(super) fn roots(&self, repo: &Repository) -> Result<Option<BTreeSet<String>>, ScmError> {
        let job = Job::Roots {
            repository: Checked::found(repo)?,
        };
        match self.run(job, &never)? {
            (Answer::Roots(roots), files) if files.is_empty() => {
                let valid = roots.as_ref().is_none_or(|ids| {
                    !ids.is_empty()
                        && ids.len() <= MAX_ROOT_WALK
                        && ids.iter().all(|id| is_full_id(id, repo.object_hash()))
                });
                held(roots, valid)
            }
            _ => Err(mismatched()),
        }
    }

    /// Starts an engine that does nothing, as a measure of what one costs.
    pub fn noop(&self) -> Result<(), ScmError> {
        match self.run(Job::Noop, &never)? {
            (Answer::Done, files) if files.is_empty() => Ok(()),
            _ => Err(mismatched()),
        }
    }

    /// Every place `repo` reads objects from, each canonical: the git directory every worktree
    /// shares, its own object directory, then every alternate object directory it borrows from,
    /// read by the engine, so the files that name them never reach this process. Refused once
    /// `stop` answers true.
    pub fn object_sources(
        &self,
        repo: &Repo,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<PathBuf>, ScmError> {
        let job = Job::Sources {
            git_dir: repo.git_dir().to_path_buf(),
        };
        match self.run(job, stop)? {
            (Answer::Sources(sources), _) => Ok(sources),
            _ => Err(mismatched()),
        }
    }

    /// The bytes of the blob `id` names exactly in `repo`, read only while `repo` reads its
    /// objects from the `approved` places, those [`Self::object_sources`] named when the caller
    /// approved them, and refused past [`MAX_FILE_BYTES`] or once `stop` answers true.
    pub fn blob(
        &self,
        repo: &Repo,
        approved: &[PathBuf],
        id: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, ScmError> {
        let job = Job::Blob {
            repository: Checked::of(repo, approved)?,
            id: id.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Blob, files) => files.into_iter().next().ok_or_else(mismatched),
            _ => Err(mismatched()),
        }
    }

    /// The repository whose worktree holds `folder`, found by the engine, so none of its files
    /// reach this process. Refused once `stop` answers true.
    pub fn locate(&self, folder: &Path, stop: &dyn Fn() -> bool) -> Result<Checked, ScmError> {
        let job = Job::Locate {
            folder: folder.to_path_buf(),
        };
        match self.run(job, stop)? {
            (Answer::Located(repository), _) => Ok(repository),
            _ => Err(mismatched()),
        }
    }

    /// The bytes of the file at `relative` in the commit `revision` names exactly in
    /// `repository`, which [`Self::locate`] found when the caller approved its object stores,
    /// `None` when that commit has no such file. Read only while the repository's worktree and
    /// object stores are still those, and refused past [`MAX_GRAPH_BYTES`] for a `.cgraph` graph
    /// and [`MAX_FILE_BYTES`] for any other file, or once `stop` answers true.
    pub fn revision_bytes(
        &self,
        repository: &Checked,
        revision: &str,
        relative: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<u8>>, ScmError> {
        let job = Job::RevisionBytes {
            repository: repository.clone(),
            revision: revision.to_owned(),
            relative: relative.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Revision, files) if files.len() <= 1 => Ok(files.into_iter().next()),
            _ => Err(mismatched()),
        }
    }

    /// The two sides of a path `sides` names in the worktree `repository`, and with
    /// `attributes`, whether the repository's attributes keep the path there out of text diffs.
    /// Refused once `stop` answers true.
    pub fn sides(
        &self,
        repository: &Checked,
        sides: SidesOf,
        attributes: Option<&str>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Sides, ScmError> {
        let job = Job::Sides {
            repository: repository.clone(),
            sides,
            attributes: attributes.map(str::to_owned),
        };
        match self.run(job, stop)? {
            (
                Answer::Sides {
                    present,
                    diff_unset,
                },
                files,
            ) => {
                let [old, new] = placed(present, files)?;
                Ok(Sides {
                    old,
                    new,
                    diff_unset,
                })
            }
            _ => Err(mismatched()),
        }
    }

    /// The commit `revision` names in `repository`, every path it touched, the refs naming it,
    /// and whether it sits at a shallow clone's edge.
    pub fn commit(
        &self,
        repository: &Checked,
        revision: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<CommitRead, ScmError> {
        let job = Job::Commit {
            repository: repository.clone(),
            revision: revision.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Commit(read), _) => Ok(read),
            _ => Err(mismatched()),
        }
    }

    /// Every path that differs from `base` to `head` in `repository`.
    pub fn range_files(
        &self,
        repository: &Checked,
        base: &str,
        head: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<CommitFiles, ScmError> {
        let job = Job::Range {
            repository: repository.clone(),
            base: base.to_owned(),
            head: head.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Files(files), _) => Ok(files),
            _ => Err(mismatched()),
        }
    }

    /// What `request`'s `head` changed against its `base` in `repository`, as
    /// [`Repo::compare`] reads it.
    pub fn compare(
        &self,
        repository: &Checked,
        request: &CompareRequest,
        stop: &dyn Fn() -> bool,
    ) -> Result<Compared, ScmError> {
        let job = Job::Compare {
            repository: repository.clone(),
            request: request.clone(),
        };
        match self.run(job, stop)? {
            (Answer::Compared(compared), _) => Ok(compared),
            _ => Err(mismatched()),
        }
    }

    /// The commit each of `revisions` names in `repository`, in their order.
    pub fn resolve<const N: usize>(
        &self,
        repository: &Checked,
        revisions: [&str; N],
        stop: &dyn Fn() -> bool,
    ) -> Result<[Resolved; N], ScmError> {
        let job = Job::Resolve {
            repository: repository.clone(),
            revisions: revisions.map(str::to_owned).into(),
        };
        match self.run(job, stop)? {
            (Answer::Resolved(resolved), _) => resolved.try_into().map_err(|_| mismatched()),
            _ => Err(mismatched()),
        }
    }

    /// The change request templates `paths` finds on the branch `base` in `repository`.
    pub fn templates(
        &self,
        repository: &Checked,
        base: &str,
        paths: &TemplatePaths<'_>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<Template>, ScmError> {
        let job = Job::Templates {
            repository: repository.clone(),
            base: base.to_owned(),
            files: paths.files.to_vec(),
            directories: paths.directories.to_vec(),
            preferred: paths.preferred.map(str::to_owned),
        };
        match self.run(job, stop)? {
            (Answer::Templates(templates), _) => Ok(templates),
            _ => Err(mismatched()),
        }
    }

    /// What each stage of the conflicted path at `path` in `repository` holds, and how they
    /// merge as text, `None` when the path is not conflicted.
    pub fn conflict_sides(
        &self,
        repository: &Checked,
        path: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<ConflictRead>, ScmError> {
        let job = Job::Conflict {
            repository: repository.clone(),
            path: path.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Conflict(None), files) if files.is_empty() => Ok(None),
            (Answer::Conflict(Some(conflict)), files) => conflict.read(files).map(Some),
            _ => Err(mismatched()),
        }
    }

    /// How merging commit `head` into commit `base` in `repository` would go, under a merge's
    /// limits.
    pub fn mergeability(
        &self,
        repository: &Checked,
        base: &str,
        head: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<Mergeability, ScmError> {
        let job = Job::Mergeability {
            repository: repository.clone(),
            base: base.to_owned(),
            head: head.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Mergeability(mergeability), _) => Ok(mergeability),
            _ => Err(mismatched()),
        }
    }

    /// What merging `preview`'s `head` into its `base` in `repository` makes of one file, as
    /// [`Repo::merge_preview`] reads it, and how its sides merge as text, under a merge's limits.
    pub fn merge_preview(
        &self,
        repository: &Checked,
        preview: MergePreview,
        stop: &dyn Fn() -> bool,
    ) -> Result<ConflictRead, ScmError> {
        let job = Job::MergePreview {
            repository: repository.clone(),
            preview,
        };
        match self.run(job, stop)? {
            (Answer::Conflict(Some(conflict)), files) => conflict.read(files),
            _ => Err(mismatched()),
        }
    }

    /// The status of the worktree `repository`, the branch `HEAD` names, the remote's page and
    /// the operation git stopped partway through. Every request for the same git directory made
    /// before a read takes its place shares that read, and every one made after shares the one
    /// next read, so a flood of requests runs at most two. A request is refused as busy when its
    /// read has not taken its place within [`STATUS_WAIT`] of it, ends once `stop` answers true,
    /// and the read once every request for it ended.
    pub fn status(
        &self,
        repository: &Checked,
        stop: &dyn Fn() -> bool,
    ) -> Result<Arc<StatusRead>, ScmError> {
        let engine = self.clone();
        let asked = repository.clone();
        FLIGHTS.ask(
            canonical(&repository.git_dir)?,
            STATUS_WAIT,
            stop,
            move |stop, begun| match engine.run_begun(
                Job::Status { repository: asked },
                stop,
                &|_| begun(),
            )? {
                (Answer::Status(read), files) if files.is_empty() => Ok(read),
                _ => Err(mismatched()),
            },
        )
    }

    /// What the whole status of the worktree `repository` holds, read however many changes it
    /// lists. Refused once `stop` answers true.
    pub fn pending(
        &self,
        repository: &Checked,
        stop: &dyn Fn() -> bool,
    ) -> Result<Pending, ScmError> {
        let job = Job::Pending {
            repository: repository.clone(),
        };
        match self.run(job, stop)? {
            (Answer::Pending(pending), files) if files.is_empty() => Ok(pending),
            _ => Err(mismatched()),
        }
    }

    /// The entry each of `asks` names in the worktree `repository`, `None` where there is none,
    /// and with `limit`, the bytes of its blob, refused past `limit`. Reads in as many engines as
    /// the blobs take frames, so the process that writes them never reads an object itself.
    /// Refused once `stop` answers true.
    pub fn entries(
        &self,
        repository: &Checked,
        head: Option<&str>,
        asks: &[(EntryAt, &str)],
        limit: Option<u64>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<Option<Entry>>, ScmError> {
        let mut entries = Vec::with_capacity(asks.len());
        self.entries_each(repository, head, asks, limit, stop, |frame| {
            entries.extend(frame);
            Ok::<_, ScmError>(())
        })?;
        Ok(entries)
    }

    /// [`Self::entries`], handing `each` the entries of one frame at a time, in order, so no
    /// more than one frame of blobs is held at once. Every frame's engine runs within the one
    /// time limit of the whole read, and a job asks for at most [`MAX_ENTRY_ASKS`] entries.
    pub fn entries_each<E: From<ScmError>>(
        &self,
        repository: &Checked,
        head: Option<&str>,
        asks: &[(EntryAt, &str)],
        limit: Option<u64>,
        stop: &dyn Fn() -> bool,
        mut each: impl FnMut(Vec<Option<Entry>>) -> Result<(), E>,
    ) -> Result<(), E> {
        let limit = limit.map(|limit| limit.min(MAX_RESTORED_BYTES));
        let deadline = Deadline::new(self.time_limit(Class::Interactive));
        let mut answered = 0;
        while let Some(rest) = asks.get(answered..).filter(|rest| !rest.is_empty()) {
            let asked = &rest[..rest.len().min(MAX_ENTRY_ASKS)];
            let job = Job::Entries {
                repository: repository.clone(),
                head: head.map(str::to_owned),
                asks: asked
                    .iter()
                    .map(|(at, path)| (*at, (*path).to_owned()))
                    .collect(),
                limit,
            };
            let entries = match self
                .run_within(job, deadline.left()?, stop, &|_| ())
                .map_err(|error| deadline.whole(error))?
            {
                (Answer::Entries(found), files) => {
                    checked_entries(found, files, asked.len(), limit)?
                }
                _ => return Err(mismatched().into()),
            };
            answered += entries.len();
            each(entries)?;
        }
        Ok(())
    }

    /// One page, from `offset` and at most `limit` long, of the commits `HEAD` reaches in
    /// `repository` that wrote the file at `relative` new bytes, newest first, each with the
    /// SHA-256 of what it wrote. Walked only while the repository's git directory and worktree
    /// are those checked, and its object stores those approved where they were, and refused once
    /// `stop` answers true.
    pub fn file_log(
        &self,
        repository: &Checked,
        relative: &str,
        offset: usize,
        limit: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<FileLog, ScmError> {
        let job = Job::FileLog {
            repository: repository.clone(),
            relative: relative.to_owned(),
            offset,
            limit,
        };
        match self.run(job, stop)? {
            (Answer::FileLog(log), files) if files.is_empty() => Ok(log),
            _ => Err(mismatched()),
        }
    }

    /// One page, from `offset` and at most `limit` long, and never longer than
    /// [`GRAPH_PAGE_LIMIT`], of the history `source` names in `repository`, as [`Repo::graph`]
    /// reads it, under a walk's limits. Refused once `stop` answers true.
    pub fn graph(
        &self,
        repository: &Checked,
        source: &HistorySource,
        offset: usize,
        limit: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<GraphPage, ScmError> {
        let limit = limit.min(GRAPH_PAGE_LIMIT);
        let job = Job::Graph {
            repository: repository.clone(),
            source: source.clone(),
            offset,
            limit,
        };
        match self.run(job, stop)? {
            (Answer::Graph(page), files) if files.is_empty() => checked_page(page, offset, limit),
            _ => Err(mismatched()),
        }
    }

    /// Every branch, remote branch and tag of `repository`, as [`Repo::refs`] reads them.
    pub fn refs(&self, repository: &Checked, stop: &dyn Fn() -> bool) -> Result<Refs, ScmError> {
        let job = Job::Refs {
            repository: repository.clone(),
        };
        match self.run(job, stop)? {
            (Answer::Refs(refs), files) if files.is_empty() => checked_refs(refs),
            _ => Err(mismatched()),
        }
    }

    /// The branches, remote branches and tags of `repository` named one of `names`, as
    /// [`Repo::refs_named`] reads them, each at a full object id of the `hash` kind. Refused
    /// past [`MAX_NAMED_REF_BYTES`] of names before the job is built.
    pub fn refs_named(
        &self,
        repository: &Checked,
        names: [Option<&str>; MAX_NAMED_REFS],
        hash: HashKind,
        stop: &dyn Fn() -> bool,
    ) -> Result<NamedRefs, ScmError> {
        bounded_names(names.iter().flatten().copied())?;
        let job = Job::NamedRefs {
            repository: repository.clone(),
            names: names.map(|name| name.map(str::to_owned)),
        };
        match self.run(job, stop)? {
            (Answer::NamedRefs(refs), files) if files.is_empty() => {
                checked_named_refs(refs, &names, hash)
            }
            _ => Err(mismatched()),
        }
    }

    /// The branch the checked-out branch of `repository` tracks, as [`Repo::upstream`] reads it,
    /// under a walk's limits.
    pub fn upstream(
        &self,
        repository: &Checked,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Upstream>, ScmError> {
        let job = Job::Upstream {
            repository: repository.clone(),
        };
        match self.run(job, stop)? {
            (Answer::Upstream(upstream), files) if files.is_empty() => Ok(upstream),
            _ => Err(mismatched()),
        }
    }

    /// Whether `git branch -d` would delete the local branch `branch` of `repository`, as
    /// [`Repo::branch_merged`] tells, under a walk's limits.
    pub fn merged(
        &self,
        repository: &Checked,
        branch: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<bool, ScmError> {
        let job = Job::Merged {
            repository: repository.clone(),
            branch: branch.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Merged(merged), files) if files.is_empty() => Ok(merged),
            _ => Err(mismatched()),
        }
    }

    /// The refs of `repository`, the branch the checked-out one tracks, and where each branch
    /// stands, as [`Repo::branch_states`] reads them, under a walk's limits. The comparisons of
    /// earlier calls for any worktree of the same repository are handed to the engine once the
    /// job holds its place, and those it makes remembered here.
    pub fn branches(
        &self,
        repository: &Checked,
        stop: &dyn Fn() -> bool,
    ) -> Result<BranchesRead, ScmError> {
        let job = Job::Branches {
            repository: repository.clone(),
            known: Vec::new(),
        };
        let handed = |job: &mut Job| {
            if let Job::Branches { known, .. } = job {
                *known = remembered(&repository.common_dir);
            }
        };
        match self.run_begun(job, stop, &handed)? {
            (Answer::Branches { read, learned }, files) if files.is_empty() => {
                let read = checked_branches(read)?;
                remember(&repository.common_dir, checked_learned(learned)?)?;
                Ok(read)
            }
            _ => Err(mismatched()),
        }
    }

    /// The stash of `repository`, newest first, as [`Repo::stashes`] reads it.
    pub fn stashes(
        &self,
        repository: &Checked,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<Stash>, ScmError> {
        let job = Job::Stashes {
            repository: repository.clone(),
        };
        match self.run(job, stop)? {
            (Answer::Stashes(stashes), files) if files.is_empty() => checked_stashes(stashes),
            _ => Err(mismatched()),
        }
    }

    /// The newest `limit` commits on the `HEAD`s of the checkouts of `repositories`, each listed
    /// once per repository under the first of its checkouts that has it, read in one engine under
    /// a walk's limits. A checkout that cannot be read is listed as unread.
    pub fn logs(
        &self,
        repositories: Vec<Vec<Checked>>,
        limit: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<Logs, ScmError> {
        let checkouts: Vec<usize> = repositories.iter().map(Vec::len).collect();
        let job = Job::Logs {
            repositories,
            limit,
        };
        match self.run(job, stop)? {
            (Answer::Logs(logs), files) if files.is_empty() => {
                checked_logs(logs, &checkouts, limit)
            }
            _ => Err(mismatched()),
        }
    }

    /// Where `HEAD` of `repository` stands against the ref `reference` names in full, each count
    /// stopping at `cap`, `None` when there is no such ref. Walked under a walk's limits, its wait
    /// for a place and its walk together no longer than `within`.
    pub fn diverged(
        &self,
        repository: &Checked,
        reference: &str,
        cap: usize,
        within: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Diverged>, ScmError> {
        let job = Job::Diverged {
            repository: repository.clone(),
            reference: reference.to_owned(),
            cap,
        };
        match self.run_within(job, within, stop, &|_| ())? {
            (Answer::Diverged(diverged), files) if files.is_empty() => {
                checked_diverged(diverged, cap)
            }
            _ => Err(mismatched()),
        }
    }

    /// The newest `limit` commits on `HEAD` of the repository holding `folder`, as a commit
    /// mention searches them, found and walked by the engine.
    pub fn mention_log(
        &self,
        folder: &Path,
        limit: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<CommitSummary>, ScmError> {
        let job = Job::MentionLog {
            folder: folder.to_path_buf(),
            limit,
        };
        match self.run(job, stop)? {
            (Answer::MentionLog(log), files) if files.is_empty() => checked_log(log, limit),
            _ => Err(mismatched()),
        }
    }

    /// The commit `revision` names in the repository holding `folder`, as a commit mention shows
    /// it, found and read by the engine.
    pub fn mention(
        &self,
        folder: &Path,
        revision: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<CommitDetail, ScmError> {
        let job = Job::Mention {
            folder: folder.to_path_buf(),
            revision: revision.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Mention(detail), files) if files.is_empty() => checked_mention(detail),
            _ => Err(mismatched()),
        }
    }

    /// Computes in a job of `class` until a limit ends it or `stop` answers true. Debug builds
    /// only.
    #[cfg(debug_assertions)]
    pub fn spin(&self, class: Class, stop: &dyn Fn() -> bool) -> Result<(), ScmError> {
        self.run(Job::Spin(class), stop).map(|_| ())
    }

    /// [`Self::spin`], its wait for a place and its run together no longer than `within`. Debug
    /// builds only.
    #[cfg(debug_assertions)]
    pub fn spin_within(
        &self,
        class: Class,
        within: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<(), ScmError> {
        self.run_within(Job::Spin(class), within, stop, &|_| ())
            .map(|_| ())
    }

    /// The limits the engine of [`Self::Binary`] holds its job to when the request asks for
    /// `asked`, sent as asked, through none of the places. Debug builds only.
    #[cfg(debug_assertions)]
    pub fn confined(&self, asked: &Limits) -> Result<Option<Limits>, ScmError> {
        let Self::Binary(binary, _) = self else {
            return Err(mismatched());
        };
        let command = at_root(process::engine_command::<Git>(binary));
        match process::run::<Git>(command, asked, Job::Confined, &[], &never)? {
            (Answer::Confined(limits), _) => Ok(limits),
            _ => Err(mismatched()),
        }
    }

    /// The names of the variables the engine's process starts with. Debug builds only.
    #[cfg(debug_assertions)]
    pub fn environment(&self) -> Result<Vec<String>, ScmError> {
        self.names(Job::Environment)
    }

    /// The file descriptors the engine's process holds open, by number. Debug builds on Linux
    /// only.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    pub fn descriptors(&self) -> Result<Vec<String>, ScmError> {
        self.names(Job::Descriptors)
    }

    #[cfg(debug_assertions)]
    fn names(&self, job: Job) -> Result<Vec<String>, ScmError> {
        match self.run(job, &never)? {
            (Answer::Names(names), _) => Ok(names),
            _ => Err(mismatched()),
        }
    }

    /// Runs `job` once a place for its class is free, ending a child process that runs it once
    /// `stop` answers true.
    fn run(&self, job: Job, stop: &dyn Fn() -> bool) -> Response {
        self.run_begun(job, stop, &|_| ())
    }

    /// [`Self::run`], handing the job to `begun` once it took its place, just before it starts,
    /// so what it carries is read while it holds the place.
    fn run_begun(&self, job: Job, stop: &dyn Fn() -> bool, begun: &dyn Fn(&mut Job)) -> Response {
        self.run_within(job, Duration::MAX, stop, begun)
    }

    /// How long a job of `class` may run in this engine.
    fn time_limit(&self, class: Class) -> Duration {
        match self {
            Self::Own => class.limits().time,
            #[cfg(debug_assertions)]
            Self::InProcess => Duration::MAX,
            #[cfg(debug_assertions)]
            Self::Binary(_, limits) => limits.time,
            #[cfg(all(debug_assertions, target_os = "linux"))]
            Self::Arena(_, limits) => limits.time,
        }
    }

    /// [`Self::run_begun`], its wait for a place and its run together no longer than `within`.
    fn run_within(
        &self,
        mut job: Job,
        within: Duration,
        stop: &dyn Fn() -> bool,
        begun: &dyn Fn(&mut Job),
    ) -> Response {
        let deadline = Instant::now().checked_add(within);
        let class = job.class();
        let (command, limits) = match self {
            Self::Own => (lifted(process::own_command::<Git>()?), class.limits()),
            #[cfg(debug_assertions)]
            Self::InProcess => {
                begun(&mut job);
                return answer(job);
            }
            #[cfg(debug_assertions)]
            Self::Binary(binary, limits) => (
                unbounded(process::engine_command::<Git>(binary)),
                limits.clone(),
            ),
            #[cfg(all(debug_assertions, target_os = "linux"))]
            Self::Arena(binary, limits) => (
                unbounded(process::arena_command::<Git>(binary, limits)),
                limits.clone(),
            ),
        };
        let limits = Limits {
            time: limits.time.min(within),
            ..limits
        };
        let _slot = class.place(&limits, stop)?;
        let limits = Limits {
            time: deadline.map_or(limits.time, |deadline| {
                limits
                    .time
                    .min(deadline.saturating_duration_since(Instant::now()))
            }),
            ..limits
        };
        begun(&mut job);
        process::held_with::<Git>(at_root(command), &limits, job, &[], stop)
    }
}

fn at_root(mut command: Command) -> Command {
    command.current_dir(WORKING_DIRECTORY);
    command
}

/// `command` with gix's allocation limit lifted in the engine it starts.
#[cfg(debug_assertions)]
fn unbounded(mut command: Command) -> Command {
    command.env(workcell_git::UNBOUNDED_VARIABLE, "1");
    command
}

/// `command` with gix's allocation limit lifted in the engine it starts while it is lifted in this
/// process, so a test of a binary that runs its own engines reaches their limits. Debug builds
/// only.
fn lifted(command: Command) -> Command {
    #[cfg(debug_assertions)]
    if env::var_os(workcell_git::UNBOUNDED_VARIABLE).is_some() {
        return unbounded(command);
    }
    command
}

fn never() -> bool {
    false
}

fn mismatched() -> ScmError {
    ScmError::Read(MISMATCHED.to_owned())
}

fn malformed() -> ScmError {
    ScmError::Read(MALFORMED.to_owned())
}

/// `answer` when it `holds` together, else refused as malformed.
fn held<T>(answer: T, holds: bool) -> Result<T, ScmError> {
    holds.then_some(answer).ok_or_else(malformed)
}

/// `stashes` once they are no more than one answer lists, each at its place in the stash.
fn checked_stashes(stashes: Vec<Stash>) -> Result<Vec<Stash>, ScmError> {
    let holds = stashes.len() <= MAX_LISTED_STASHES
        && stashes
            .iter()
            .enumerate()
            .all(|(at, stash)| stash.index == at);
    held(stashes, holds)
}

/// `diverged` once neither of its counts goes past `cap`.
fn checked_diverged(diverged: Option<Diverged>, cap: usize) -> Result<Option<Diverged>, ScmError> {
    let holds = diverged
        .as_ref()
        .is_none_or(|apart| apart.ahead <= cap && apart.behind <= cap);
    held(diverged, holds)
}

/// `detail` once it lists no more files than a mention shows.
fn checked_mention(detail: CommitDetail) -> Result<CommitDetail, ScmError> {
    let holds = detail.files.len() <= COMMIT_FILES;
    held(detail, holds)
}

/// `learned` once it holds no more comparisons than are remembered at once.
fn checked_learned(learned: Vec<KnownApart>) -> Result<Vec<KnownApart>, ScmError> {
    let holds = learned.len() <= MAX_REMEMBERED_COMPARISONS;
    held(learned, holds)
}

/// `log` once it holds no more than the `limit` commits asked for.
fn checked_log(log: Vec<CommitSummary>, limit: usize) -> Result<Vec<CommitSummary>, ScmError> {
    let holds = log.len() <= limit;
    held(log, holds)
}

/// `refs` once they list no more names than one answer holds.
fn checked_refs(refs: Refs) -> Result<Refs, ScmError> {
    let listed = refs.branches.len() + refs.remotes.len() + refs.tags.len();
    held(refs, listed <= MAX_LISTED_REFS)
}

/// `refs` once they hold only refs named one of `names`, each kind of each name at most once,
/// each at no commit or at a full object id of the `hash` kind.
fn checked_named_refs(
    refs: NamedRefs,
    names: &[Option<&str>],
    hash: HashKind,
) -> Result<NamedRefs, ScmError> {
    let distinct: BTreeSet<(RefKind, &str)> = refs
        .found
        .iter()
        .map(|found| (found.kind, found.name.as_str()))
        .collect();
    let holds = distinct.len() == refs.found.len()
        && refs.found.iter().all(|found| {
            names.contains(&Some(found.name.as_str()))
                && found
                    .commit
                    .as_deref()
                    .is_none_or(|commit| is_full_id(commit, hash))
        });
    held(refs, holds)
}

/// Refuses `names` once they take more than [`MAX_NAMED_REF_BYTES`] together, as a request past
/// its frame is refused.
fn bounded_names<'name>(names: impl IntoIterator<Item = &'name str>) -> Result<(), ScmError> {
    let size: usize = names.into_iter().map(str::len).sum();
    if size <= MAX_NAMED_REF_BYTES {
        return Ok(());
    }
    Err(EngineError::TooLarge {
        what: process::CALL_INPUT,
        size: size as u64,
        limit: MAX_NAMED_REF_BYTES as u64,
    }
    .into())
}

/// Whether `id` is a full object id of the `hash` kind as git writes one, so no option or
/// revision expression passes for it.
fn is_full_id(id: &str, hash: HashKind) -> bool {
    id.len() == hash.len_in_hex()
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `read` once its refs and branches are no more than one answer holds, and each count of
/// commits apart stops where [`MAX_DIVERGENCE`] says.
fn checked_branches(read: BranchesRead) -> Result<BranchesRead, ScmError> {
    let counted = |ahead: usize| ahead <= MAX_DIVERGENCE + 1;
    let holds = read.states.branches.len() <= MAX_LISTED_REFS
        && read.states.branches.iter().all(|state| {
            state
                .upstream
                .as_ref()
                .is_none_or(|apart| counted(apart.ahead) && counted(apart.behind))
                && match state.base {
                    Some(BaseState::Unmerged { ahead }) => counted(ahead),
                    _ => true,
                }
        });
    let read = held(read, holds)?;
    Ok(BranchesRead {
        refs: checked_refs(read.refs)?,
        ..read
    })
}

/// The entries `found` names, with the blobs `files` holds once `limit` asked for them, as long
/// as they answer at least one and at most `asked` entries, one blob each found, none past
/// `limit`, and each a valid id and mode.
fn checked_entries(
    found: Vec<Option<Found>>,
    files: Vec<Vec<u8>>,
    asked: usize,
    limit: Option<u64>,
) -> Result<Vec<Option<Entry>>, ScmError> {
    let blobs = found.iter().flatten().count();
    let holds = (1..=asked).contains(&found.len())
        && match limit {
            Some(limit) => {
                files.len() == blobs && files.iter().all(|file| file.len() as u64 <= limit)
            }
            None => files.is_empty(),
        };
    let found = held(found, holds)?;
    let mut files = files.into_iter();
    found
        .into_iter()
        .map(|found| {
            found
                .map(|found| {
                    Ok(Entry {
                        id: ObjectId::from_hex(found.id.as_bytes()).map_err(|_| malformed())?,
                        mode: Mode::from_bits(found.mode).ok_or_else(malformed)?,
                        bytes: limit.and_then(|_| files.next()),
                    })
                })
                .transpose()
        })
        .collect()
}

/// What [`Engine::entries`] answers in the engine: the entry each of `asks` names, and with
/// `limit`, its blob, for as many entries as the frame's files hold, never fewer than one.
fn entries_of(
    repository: &Checked,
    head: Option<&str>,
    asks: &[(EntryAt, String)],
    limit: Option<u64>,
) -> Response {
    let repo = repository.open()?;
    let index = repo.index_or_empty().map_err(read_error)?;
    let head = head
        .map(|head| ObjectId::from_hex(head.as_bytes()).map_err(read_error))
        .transpose()?;
    let (mut found, mut files, mut room) = (Vec::new(), Vec::new(), MAX_FILES_BYTES);
    for (at, path) in asks {
        let stage = match at {
            EntryAt::Head => None,
            EntryAt::Index => Some(Stage::Unconflicted),
            EntryAt::Current => Some(Stage::Ours),
            EntryAt::Incoming => Some(Stage::Theirs),
        };
        let entry = match stage {
            None => match head {
                Some(head) => commit_entry(&repo, head, path)?,
                None => None,
            },
            Some(stage) => index
                .entry_by_path_and_stage(path.as_str().into(), stage)
                .map(|entry| (entry.id, entry.mode)),
        };
        if let (Some(limit), Some((id, _))) = (limit, entry) {
            if files.len() == usize::from(MAX_FILES) {
                break;
            }
            let blob = blob_within(&repo, id, limit)?;
            if blob.len() > room && !found.is_empty() {
                break;
            }
            room = room.saturating_sub(blob.len());
            files.push(blob);
        }
        found.push(entry.map(|(id, mode)| Found {
            id: id.to_string(),
            mode: mode.bits(),
        }));
    }
    Ok((Answer::Entries(found), files))
}

/// `refs` cut to [`MAX_LISTED_REFS`] names that take at most [`MAX_REFS_BYTES`] of JSON:
/// branches first, then remote branches, then tags.
fn listed_refs(mut refs: Refs) -> Refs {
    let mut room = Room::new();
    for list in [&mut refs.branches, &mut refs.remotes, &mut refs.tags] {
        let fitting = room.take(list);
        refs.truncated |= fitting < list.len();
        list.truncate(fitting);
    }
    refs
}

/// `states` with their branches cut as [`listed_refs`] cuts names.
fn listed_states(mut states: BranchStates) -> BranchStates {
    let fitting = Room::new().take(&states.branches);
    states.truncated = fitting < states.branches.len();
    states.branches.truncate(fitting);
    states
}

/// The one time limit every engine of an operation runs within together.
struct Deadline {
    at: Option<Instant>,
    limit: Duration,
}

impl Deadline {
    fn new(limit: Duration) -> Self {
        Self {
            at: Instant::now().checked_add(limit),
            limit,
        }
    }

    /// What is left of it, refused once nothing is.
    fn left(&self) -> Result<Duration, ScmError> {
        let Some(at) = self.at else {
            return Ok(Duration::MAX);
        };
        match at.saturating_duration_since(Instant::now()) {
            left if left.is_zero() => Err(ScmError::TimeLimit(self.limit.as_secs())),
            left => Ok(left),
        }
    }

    /// `error`, naming this whole limit where an engine ran out of what was left of it.
    fn whole(&self, error: ScmError) -> ScmError {
        match error {
            ScmError::TimeLimit(_) => ScmError::TimeLimit(self.limit.as_secs()),
            error => error,
        }
    }
}

/// What is left of one answer's room for listed names.
struct Room {
    names: usize,
    bytes: usize,
}

impl Room {
    fn new() -> Self {
        Self {
            names: MAX_LISTED_REFS,
            bytes: MAX_REFS_BYTES,
        }
    }

    /// How many of `listed`, from the first, fit what is left, which they then take. Once one
    /// does not fit, nothing later does.
    fn take<T: Serialize>(&mut self, listed: &[T]) -> usize {
        listed
            .iter()
            .take_while(|item| {
                let bytes = json_bytes(*item);
                let fits = self.names > 0 && bytes <= self.bytes;
                match fits {
                    true => (self.names, self.bytes) = (self.names - 1, self.bytes - bytes),
                    false => self.names = 0,
                }
                fits
            })
            .count()
    }
}

/// `page` once it holds at most `limit` commits from `offset`, goes on past them when it says it
/// does, and lays out exactly its commits, in order, on at most [`MAX_GRAPH_LANES`] lanes with
/// every node on one of them. A page the engine answered otherwise is refused before anything
/// sizes or loops by it.
fn checked_page(page: GraphPage, offset: usize, limit: usize) -> Result<GraphPage, ScmError> {
    let commits = &page.history.commits;
    let layout = &page.layout;
    let end = offset.checked_add(commits.len()).ok_or_else(malformed)?;
    let goes_on = page
        .history
        .next
        .is_none_or(|next| !commits.is_empty() && next == end);
    let lanes = layout.max_lanes <= MAX_GRAPH_LANES
        && layout.rows.iter().all(|row| {
            row.column < layout.max_lanes
                && row.input.len() <= layout.max_lanes
                && row.output.len() <= layout.max_lanes
        });
    let laid = layout.rows.len() <= commits.len() + MARKER_ROWS
        && layout
            .rows
            .iter()
            .filter_map(|row| row.id.as_deref())
            .eq(commits.iter().map(|commit| commit.commit.id.as_str()));
    match commits.len() <= limit && goes_on && lanes && laid {
        true => Ok(page),
        false => Err(malformed()),
    }
}

/// What [`Engine::logs`] answers for `repositories`: the newest `limit` of their commits, each
/// once per repository, its messages and the reasons a checkout was not read cut to a page line.
fn logs_of(repositories: &[Vec<Checked>], limit: usize) -> Logs {
    let mut logs = Logs::default();
    for (repository, checkouts) in repositories.iter().enumerate() {
        let mut seen = HashSet::new();
        for (checkout, checked) in checkouts.iter().enumerate() {
            match checked.repo().and_then(|repo| repo.log_page(0, limit)) {
                Ok(page) => logs.commits.extend(
                    page.into_iter()
                        .filter(|commit| seen.insert(commit.id.clone()))
                        .map(|commit| {
                            let mut logged = Logged {
                                repository,
                                checkout,
                                id: commit.id,
                                summary: commit.summary,
                                author: commit.author,
                                committed: commit.committed,
                            };
                            shorten(&mut logged.summary, MAX_PAGE_LINE_BYTES, LINE_CUT);
                            shorten(&mut logged.author, MAX_PAGE_LINE_BYTES, LINE_CUT);
                            logged
                        }),
                ),
                Err(error) => {
                    let mut error = error.to_string();
                    shorten(&mut error, MAX_PAGE_LINE_BYTES, LINE_CUT);
                    logs.unread.push(Unread {
                        repository,
                        checkout,
                        error,
                    });
                }
            }
        }
    }
    logs.commits.sort_by_key(|commit| Reverse(commit.committed));
    logs.commits.truncate(limit);
    logs
}

/// `logs` once it lists at most `limit` commits and as many unread checkouts as were asked for,
/// each under a checkout asked for, and no text longer than a page line. `checkouts` counts the
/// checkouts asked for of each repository.
fn checked_logs(logs: Logs, checkouts: &[usize], limit: usize) -> Result<Logs, ScmError> {
    let asked = |repository: usize, checkout: usize| {
        checkouts
            .get(repository)
            .is_some_and(|count| checkout < *count)
    };
    let lines = |texts: &[&String]| texts.iter().all(|text| text.len() <= MAX_PAGE_LINE_BYTES);
    let holds = logs.commits.len() <= limit
        && logs.unread.len() <= checkouts.iter().sum()
        && logs.commits.iter().all(|commit| {
            asked(commit.repository, commit.checkout)
                && lines(&[&commit.id, &commit.summary, &commit.author])
        })
        && logs
            .unread
            .iter()
            .all(|unread| asked(unread.repository, unread.checkout) && lines(&[&unread.error]));
    held(logs, holds)
}

#[expect(clippy::disallowed_methods, reason = "runs in the __git-engine worker")]
fn reachable_roots(repo: &Repository) -> Result<Option<BTreeSet<String>>, ScmError> {
    if repo.is_shallow().map_err(read_error)? {
        return Ok(None);
    }
    let Some(head) = repo
        .head()
        .map_err(read_error)?
        .try_into_peeled_id()
        .map_err(read_error)?
    else {
        return Ok(None);
    };
    let mut roots = BTreeSet::new();
    for (index, info) in repo.rev_walk([head]).all().map_err(read_error)?.enumerate() {
        if index >= MAX_ROOT_WALK {
            return Ok(None);
        }
        let info = info.map_err(read_error)?;
        if info.parent_ids.is_empty() {
            roots.insert(info.id.to_string());
        }
    }
    Ok((!roots.is_empty()).then_some(roots))
}

/// Runs `job`: what the engine's process does with a request.
#[expect(clippy::disallowed_methods, reason = "runs in the __git-engine worker")]
fn answer(job: Job) -> Response {
    match job {
        Job::Noop => Ok((Answer::Done, Vec::new())),
        Job::Sources { git_dir } => {
            let repo = workcell_git::open(git_dir).map_err(read_error)?;
            Ok((Answer::Sources(object_sources_of(&repo)?), Vec::new()))
        }
        Job::Locate { folder } => Ok((Answer::Located(Checked::holding(&folder)?), Vec::new())),
        Job::Roots { repository } => Ok((
            Answer::Roots(reachable_roots(&repository.open()?)?),
            Vec::new(),
        )),
        Job::Blob { repository, id } => {
            let repo = repository.open()?;
            let id =
                ObjectId::from_hex(id.as_bytes()).map_err(|_| ScmError::InvalidRevision(id))?;
            Ok((Answer::Blob, vec![bounded_blob(&repo, id)?]))
        }
        Job::RevisionBytes {
            repository,
            revision,
            relative,
        } => {
            let bytes = RevisionReader::new(repository.open()?).bytes(&revision, &relative)?;
            Ok((Answer::Revision, bytes.into_iter().collect()))
        }
        Job::Sides {
            repository,
            sides,
            attributes,
        } => {
            let repo = repository.repo()?;
            let (old, new) = read_sides(&repo, &sides)?;
            let diff_unset = match attributes {
                Some(path) => repo.diff_unset(&path)?,
                None => false,
            };
            let (present, files) = files([old, new]);
            Ok((
                Answer::Sides {
                    present,
                    diff_unset,
                },
                files,
            ))
        }
        Job::Commit {
            repository,
            revision,
        } => {
            let repo = repository.repo()?;
            let commit = repo.commit(&revision)?;
            let read = CommitRead {
                files: repo.commit_files(&commit.id)?,
                refs: repo.refs_at(&commit.id)?,
                boundary: repo.boundary(&commit.id)?,
                commit,
            };
            Ok((Answer::Commit(read), Vec::new()))
        }
        Job::Range {
            repository,
            base,
            head,
        } => Ok((
            Answer::Files(repository.repo()?.range_files(&base, &head)?),
            Vec::new(),
        )),
        Job::Compare {
            repository,
            request,
        } => Ok((
            Answer::Compared(repository.repo()?.compare(&request)?),
            Vec::new(),
        )),
        Job::Resolve {
            repository,
            revisions,
        } => {
            let repo = repository.repo()?;
            let resolved = revisions
                .iter()
                .map(|revision| repo.resolve_revision(revision))
                .collect::<Result<_, _>>()?;
            Ok((Answer::Resolved(resolved), Vec::new()))
        }
        Job::Templates {
            repository,
            base,
            files,
            directories,
            preferred,
        } => {
            let paths = TemplatePaths {
                files: &files,
                directories: &directories,
                preferred: preferred.as_deref(),
            };
            let templates = repository.repo()?.change_request_templates(&base, &paths)?;
            Ok((Answer::Templates(templates), Vec::new()))
        }
        Job::Conflict { repository, path } => match repository.repo()?.conflict_sides(&path)? {
            Some(sides) => {
                let (conflict, files) = Conflict::of(sides)?;
                Ok((Answer::Conflict(Some(conflict)), files))
            }
            None => Ok((Answer::Conflict(None), Vec::new())),
        },
        Job::Mergeability {
            repository,
            base,
            head,
        } => Ok((
            Answer::Mergeability(repository.repo()?.mergeability(&base, &head)?),
            Vec::new(),
        )),
        Job::MergePreview {
            repository,
            preview,
        } => {
            let sides = repository.repo()?.merge_preview(
                &preview.base,
                &preview.head,
                &preview.path,
                preview.from.as_deref(),
                preview.labels,
            )?;
            let (conflict, files) = Conflict::of(sides)?;
            Ok((Answer::Conflict(Some(conflict)), files))
        }
        Job::Status { repository } => Ok((
            Answer::Status(StatusRead::of(&repository.repo()?)?),
            Vec::new(),
        )),
        Job::Pending { repository } => {
            let changes = repository.repo()?.status_on(Some(STATUS_THREADS))?;
            Ok((Answer::Pending(Pending::of(&changes)), Vec::new()))
        }
        Job::Entries {
            repository,
            head,
            asks,
            limit,
        } => entries_of(&repository, head.as_deref(), &asks, limit),
        Job::FileLog {
            repository,
            relative,
            offset,
            limit,
        } => {
            let log = file_log_in(&repository.open()?, &relative, offset, limit)?;
            Ok((Answer::FileLog(log), Vec::new()))
        }
        Job::Graph {
            repository,
            source,
            offset,
            limit,
        } => Ok((
            Answer::Graph(repository.repo()?.graph(&source, offset, limit)?),
            Vec::new(),
        )),
        Job::Refs { repository } => Ok((
            Answer::Refs(listed_refs(repository.repo()?.refs()?)),
            Vec::new(),
        )),
        Job::NamedRefs { repository, names } => {
            let names = names.iter().flatten().map(String::as_str);
            bounded_names(names.clone())?;
            Ok((
                Answer::NamedRefs(repository.repo()?.refs_named(names)?),
                Vec::new(),
            ))
        }
        Job::Upstream { repository } => {
            Ok((Answer::Upstream(repository.repo()?.upstream()?), Vec::new()))
        }
        Job::Merged { repository, branch } => Ok((
            Answer::Merged(repository.repo()?.branch_merged(&branch)?),
            Vec::new(),
        )),
        Job::Branches { repository, known } => {
            let repo = repository.repo()?;
            let (states, learned) = repo.branch_states_knowing(known)?;
            let read = BranchesRead {
                refs: listed_refs(repo.refs()?),
                upstream: repo.upstream()?,
                states: listed_states(states),
            };
            Ok((Answer::Branches { read, learned }, Vec::new()))
        }
        Job::Stashes { repository } => {
            let mut stashes = repository.repo()?.stashes()?;
            stashes.truncate(MAX_LISTED_STASHES);
            for stash in &mut stashes {
                shorten(&mut stash.message, MAX_PAGE_LINE_BYTES, LINE_CUT);
            }
            Ok((Answer::Stashes(stashes), Vec::new()))
        }
        Job::Logs {
            repositories,
            limit,
        } => Ok((Answer::Logs(logs_of(&repositories, limit)), Vec::new())),
        Job::Diverged {
            repository,
            reference,
            cap,
        } => Ok((
            Answer::Diverged(diverged_of(&repository.open()?, &reference, cap)?),
            Vec::new(),
        )),
        Job::MentionLog { folder, limit } => Ok((
            Answer::MentionLog(log_of(&mentioned(&folder)?, limit)?),
            Vec::new(),
        )),
        Job::Mention { folder, revision } => Ok((
            Answer::Mention(detail_of(&mentioned(&folder)?, &revision)?),
            Vec::new(),
        )),
        #[cfg(debug_assertions)]
        Job::Spin(_) => loop {
            hint::spin_loop();
        },
        #[cfg(debug_assertions)]
        Job::Confined => Ok((
            Answer::Confined(process::confined_to().cloned()),
            Vec::new(),
        )),
        #[cfg(debug_assertions)]
        Job::Environment => Ok((
            Answer::Names(
                env::vars_os()
                    .map(|(name, _)| name.to_string_lossy().into_owned())
                    .collect(),
            ),
            Vec::new(),
        )),
        #[cfg(all(debug_assertions, target_os = "linux"))]
        Job::Descriptors => Ok((Answer::Names(descriptors()?), Vec::new())),
    }
}

/// The repository holding `folder`, found as a commit mention finds it, a bare one included.
#[expect(clippy::disallowed_methods, reason = "runs in the __git-engine worker")]
fn mentioned(folder: &Path) -> Result<gix::Repository, ScmError> {
    let mut repo = workcell_git::discover(folder).map_err(|error| match error.is_not_found() {
        true => ScmError::NotARepository(folder.to_path_buf()),
        false => read_error(error),
    })?;
    repo.objects.refresh_never();
    Ok(repo)
}

fn read_sides(repo: &Repo, sides: &SidesOf) -> Result<BlobSides, ScmError> {
    let indexed = |path| Ok::<_, ScmError>(repo.indexed_file(path)?.map(|file| file.bytes));
    match sides {
        SidesOf::Index { before } => Ok((indexed(before)?, None)),
        SidesOf::Staged { before, path } => Ok((repo.head_bytes(before)?, indexed(path)?)),
        SidesOf::Commit {
            revision,
            path,
            from,
        } => repo.commit_bytes(revision, path, from.as_deref()),
        SidesOf::Range {
            base,
            head,
            path,
            from,
        } => repo.range_sides(base, head, path, from.as_deref()),
        SidesOf::Compare { old, new } => repo.compare_bytes(old, new),
        SidesOf::Change {
            relative,
            from,
            staged,
        } => repo.side_bytes(relative, from.as_deref(), *staged),
    }
}

/// The numbers of this process's open file descriptors, less the one that lists them.
#[cfg(all(debug_assertions, target_os = "linux"))]
fn descriptors() -> Result<Vec<String>, ScmError> {
    let listing = canonical(Path::new(OWN_DESCRIPTORS))?;
    let mut numbers = Vec::new();
    for entry in fs::read_dir(&listing).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        if fs::read_link(entry.path()).is_ok_and(|target| target == listing) {
            continue;
        }
        numbers.push(entry.file_name().to_string_lossy().into_owned());
    }
    numbers.sort();
    Ok(numbers)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_git::testing::{Link, write_pack};

    use super::*;
    use crate::fs::tree::GitMark;
    use crate::scm::graph::{GraphLayout, GraphRow, Lane, LaneColor, RowKind};
    use crate::scm::repo::{
        BranchState, ChangeKind, CommitFile, Divergence, HistoryCommit, HistoryPage, NamedRef,
        RefTarget,
    };

    const TIP: &[u8] = b"tip";
    const SMALL_BASE: u64 = 1024;
    const OBJECTS: &str = "objects";
    const ALTERNATES: &str = "objects/info/alternates";
    const PLAIN: &str = "src/lib.rs";
    const QUOTE: &str = "\"";
    const BACKSLASH: &str = "\\";
    const CONTROL: &str = "\u{1}";
    const WIDE: &str = "ünïcödé/文字.txt";
    /// Enough escaped characters that counting one short would pass the framing's slack.
    const ESCAPES: usize = 256;

    fn change(relative: &str, from: Option<&str>) -> Change {
        Change {
            relative: relative.to_owned(),
            from: from.map(str::to_owned),
            path: Path::new("/work").join(relative),
            staged: true,
            mark: GitMark::Renamed,
            repository: false,
        }
    }

    fn repository() -> (TempDir, Repo, ObjectId) {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = gix::init(dir.path()).unwrap().git_dir().to_path_buf();
        let tip = write_pack(&git_dir.join(OBJECTS), SMALL_BASE, &[Link::Insert(TIP)]);
        let repo = Repo::discover(dir.path()).unwrap();
        (dir, repo, tip)
    }

    #[test]
    fn a_blob_reads_from_the_repository_checked() {
        let (_dir, repo, tip) = repository();
        let engine = Engine::current();
        let approved = engine.object_sources(&repo, &never).unwrap();
        assert_eq!(
            engine
                .blob(&repo, &approved, &tip.to_string(), &never)
                .unwrap(),
            TIP
        );
    }

    #[test]
    fn an_operation_past_its_one_time_limit_admits_no_further_engine() {
        let spent = Deadline::new(Duration::ZERO);
        let unbounded = Deadline::new(Duration::MAX);

        assert!(matches!(spent.left(), Err(ScmError::TimeLimit(0))));
        assert_eq!(unbounded.left().unwrap(), Duration::MAX);
    }

    #[test_case(usize::from(MAX_FILES) + 1, 1, usize::from(MAX_FILES) ; "more_files_than_a_frame_carries")]
    #[test_case(2, MAX_FILES_BYTES / 2 + 1, 1 ; "more_bytes_than_a_frame_carries")]
    fn a_frame_carries_at_most_its_files_and_the_entries_past_them_follow(
        count: usize,
        size: usize,
        framed: usize,
    ) {
        let (dir, repo, _) = repository();
        let paths: Vec<String> = (0..count).map(|index| format!("{index}.txt")).collect();
        let contents: Vec<Vec<u8>> = (0..count)
            .map(|index| vec![b'a' + u8::try_from(index).unwrap(); size])
            .collect();
        for (path, content) in paths.iter().zip(&contents) {
            fs::write(dir.path().join(path), content).unwrap();
            repo.stage(path).unwrap();
        }
        let checked = Checked::worktree(&repo).unwrap();
        let owned: Vec<_> = paths
            .iter()
            .map(|path| (EntryAt::Index, path.clone()))
            .collect();

        let (answer, files) = entries_of(&checked, None, &owned, Some(MAX_RESTORED_BYTES)).unwrap();
        let Answer::Entries(found) = answer else {
            panic!("an entries answer");
        };
        assert_eq!((found.len(), files.len()), (framed, framed));

        let asks: Vec<_> = paths
            .iter()
            .map(|path| (EntryAt::Index, path.as_str()))
            .collect();
        let entries = Engine::current()
            .entries(&checked, None, &asks, Some(MAX_RESTORED_BYTES), &never)
            .unwrap();
        let read: Vec<_> = entries
            .into_iter()
            .map(|entry| entry.and_then(|entry| entry.bytes))
            .collect();
        let expected: Vec<_> = contents.into_iter().map(Some).collect();
        assert!(read == expected, "every entry reads back whole");
    }

    #[test]
    fn entries_past_what_one_job_asks_for_are_read_by_further_jobs() {
        let (_dir, repo, _) = repository();
        let checked = Checked::worktree(&repo).unwrap();
        let asks = vec![(EntryAt::Index, PLAIN); MAX_ENTRY_ASKS + 1];
        let mut answered = Vec::new();

        Engine::current()
            .entries_each(&checked, None, &asks, None, &never, |entries| {
                answered.push(entries.len());
                Ok::<_, ScmError>(())
            })
            .unwrap();

        assert_eq!(answered, [MAX_ENTRY_ASKS, 1]);
    }

    /// A repository that borrows objects from another store since it was checked is refused
    /// before any object is read.
    #[test]
    fn a_repository_reading_objects_from_elsewhere_than_checked_is_refused() {
        let (_dir, repo, _) = repository();
        let approved = Engine::current().object_sources(&repo, &never).unwrap();
        let checked = Checked::of(&repo, &approved).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(
            repo.git_dir().join(ALTERNATES),
            elsewhere.path().as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        assert!(matches!(
            checked.open(),
            Err(ScmError::Read(why)) if why == REPOSITORY_CHANGED
        ));
    }

    #[test_case(PLAIN, None ; "a_plain_path")]
    #[test_case(&QUOTE.repeat(ESCAPES), None ; "a_path_of_quotes")]
    #[test_case(&BACKSLASH.repeat(ESCAPES), None ; "a_path_of_backslashes")]
    #[test_case(&CONTROL.repeat(ESCAPES), None ; "a_path_of_control_characters")]
    #[test_case(WIDE, None ; "a_path_of_wide_characters")]
    #[test_case(PLAIN, Some(&QUOTE.repeat(ESCAPES)) ; "a_rename_from_an_escaped_path")]
    fn a_change_never_takes_more_json_than_counted(relative: &str, from: Option<&str>) {
        let change = change(relative, from);
        let json = serde_json::to_vec(&change).unwrap();
        assert!(json.len() <= change_bytes(&change), "{}", json.len());
    }

    #[test]
    fn changes_past_the_bytes_given_are_cut() {
        let mut changes = vec![change(PLAIN, None); 3];
        let two = 2 * change_bytes(&changes[0]);
        assert!(cut(&mut changes, two));
        assert_eq!(changes.len(), 2);
        assert!(!cut(&mut changes, two));
        assert_eq!(changes.len(), 2);
    }

    #[test]
    fn changes_past_the_most_listed_are_cut() {
        let mut changes = vec![change(PLAIN, None); MAX_STATUS_CHANGES + 1];
        assert!(cut(&mut changes, usize::MAX));
        assert_eq!(changes.len(), MAX_STATUS_CHANGES);
        assert!(!cut(&mut changes, usize::MAX));
    }

    const OFFSET: usize = 10;
    /// A binary no engine starts from.
    const MISSING_ENGINE: &str = "/nonexistent/caudra";
    const FIRST: &str = "1111111111111111111111111111111111111111";
    const SECOND: &str = "2222222222222222222222222222222222222222";
    const OTHER: &str = "3333333333333333333333333333333333333333";

    fn lane(id: &str) -> Lane {
        Lane {
            id: id.to_owned(),
            color: LaneColor::Current,
            remote_only: false,
        }
    }

    fn row(id: &str, parent: &str) -> GraphRow {
        GraphRow {
            id: Some(id.to_owned()),
            kind: RowKind::Node,
            column: 0,
            color: LaneColor::Current,
            input: vec![lane(id)],
            output: vec![lane(parent)],
        }
    }

    fn history_commit(id: &str, parent: &str) -> HistoryCommit {
        HistoryCommit {
            commit: Commit {
                id: id.to_owned(),
                summary: String::new(),
                body: None,
                author: String::new(),
                email: String::new(),
                committed: 0,
                parents: vec![parent.to_owned()],
            },
            refs: Vec::new(),
            boundary: false,
            remote_only: false,
        }
    }

    /// Two commits from [`OFFSET`] on one lane, the walk going on past them.
    fn page() -> GraphPage {
        GraphPage {
            history: HistoryPage {
                commits: vec![history_commit(FIRST, SECOND), history_commit(SECOND, OTHER)],
                next: Some(OFFSET + 2),
                head: None,
                shallow: false,
            },
            layout: GraphLayout {
                rows: vec![row(FIRST, SECOND), row(SECOND, OTHER)],
                max_lanes: 1,
            },
            upstream: None,
        }
    }

    #[test]
    fn a_page_that_holds_together_is_taken() {
        assert_eq!(
            checked_page(page(), OFFSET, GRAPH_PAGE_LIMIT).unwrap(),
            page()
        );
    }

    #[test_case(|_| (), 1 ; "more_commits_than_asked_for")]
    #[test_case(|page| { page.history.commits.clear(); page.layout.rows.clear(); page.history.next = Some(OFFSET) }, GRAPH_PAGE_LIMIT ; "an_empty_page_that_goes_on")]
    #[test_case(|page| page.history.next = Some(OFFSET + 1), GRAPH_PAGE_LIMIT ; "a_next_page_inside_this_one")]
    #[test_case(|page| page.history.next = Some(OFFSET + 3), GRAPH_PAGE_LIMIT ; "a_next_page_past_a_gap")]
    #[test_case(|page| page.layout.rows[0].column = usize::MAX, GRAPH_PAGE_LIMIT ; "a_node_off_every_lane")]
    #[test_case(|page| page.layout.rows[0].column = 1, GRAPH_PAGE_LIMIT ; "a_node_past_the_widest_row")]
    #[test_case(|page| { page.layout.max_lanes = MAX_GRAPH_LANES + 1 }, GRAPH_PAGE_LIMIT ; "more_lanes_than_a_walk_reaches")]
    #[test_case(|page| page.layout.rows[1].output.push(lane(OTHER)), GRAPH_PAGE_LIMIT ; "a_row_wider_than_the_page_says")]
    #[test_case(|page| page.layout.rows[1].input.push(lane(OTHER)), GRAPH_PAGE_LIMIT ; "a_row_coming_in_wider_than_the_page_says")]
    #[test_case(|page| page.layout.rows[1].id = Some(OTHER.to_owned()), GRAPH_PAGE_LIMIT ; "a_row_for_another_commit")]
    #[test_case(|page| { page.layout.rows.pop(); }, GRAPH_PAGE_LIMIT ; "a_commit_without_a_row")]
    #[test_case(|page| page.layout.rows.extend((0..=MARKER_ROWS).map(|_| GraphRow { id: None, kind: RowKind::Incoming, ..row(FIRST, SECOND) })), GRAPH_PAGE_LIMIT ; "more_rows_than_commits_and_markers")]
    fn a_page_that_does_not_hold_together_is_refused(spoil: fn(&mut GraphPage), limit: usize) {
        let mut page = page();
        spoil(&mut page);
        assert!(matches!(
            checked_page(page, OFFSET, limit),
            Err(ScmError::Read(why)) if why == MALFORMED
        ));
    }

    fn target(name: String) -> RefTarget {
        RefTarget {
            name,
            target: FIRST.to_owned(),
        }
    }

    fn names(count: usize) -> Vec<RefTarget> {
        (0..count).map(|index| target(index.to_string())).collect()
    }

    /// The names a request asks for: the first of [`names`].
    const ASKED_NAMES: [Option<&str>; MAX_NAMED_REFS] = [Some("0"), None];

    /// A ref of `kind` named the `index`th of [`names`], at `commit`.
    fn found(kind: RefKind, index: usize, commit: Option<&str>) -> NamedRef {
        NamedRef {
            kind,
            name: index.to_string(),
            commit: commit.map(str::to_owned),
        }
    }

    fn named(found: Vec<NamedRef>) -> NamedRefs {
        NamedRefs {
            found,
            current: None,
        }
    }

    /// The name [`ASKED_NAMES`] asks for as a branch at `commit`.
    fn named_at(commit: &str) -> NamedRefs {
        named(vec![found(RefKind::Branch, 0, Some(commit))])
    }

    #[test]
    fn named_refs_of_one_name_each_at_a_full_id_or_no_commit_hold() {
        let refs = named(vec![
            found(RefKind::Branch, 0, Some(FIRST)),
            found(RefKind::Remote, 0, None),
            found(RefKind::Tag, 0, Some(SECOND)),
        ]);
        let held = checked_named_refs(refs.clone(), &ASKED_NAMES, HashKind::Sha1).unwrap();
        assert_eq!(held, refs);
    }

    /// What refusing names of `size` bytes in all says.
    fn names_too_large(size: usize) -> String {
        EngineError::TooLarge {
            what: process::CALL_INPUT,
            size: size as u64,
            limit: MAX_NAMED_REF_BYTES as u64,
        }
        .to_string()
    }

    /// Names past what one job carries are refused before any engine starts, so an engine that
    /// cannot start never fails them.
    #[test_case(MAX_NAMED_REF_BYTES / MAX_NAMED_REFS, true ; "names_as_long_as_one_job_carries")]
    #[test_case(MAX_NAMED_REF_BYTES / MAX_NAMED_REFS + 1, false ; "names_past_what_one_job_carries")]
    fn named_refs_past_what_one_job_carries_are_refused_before_an_engine_starts(
        length: usize,
        starts: bool,
    ) {
        let (_dir, repo, _) = repository();
        let checked = Checked::worktree(&repo).unwrap();
        let name = "a".repeat(length);
        let engine = Engine::Binary(PathBuf::from(MISSING_ENGINE), INTERACTIVE_LIMITS);

        let refused = engine.refs_named(
            &checked,
            [Some(name.as_str()), Some(name.as_str())],
            HashKind::Sha1,
            &never,
        );

        let too_large = names_too_large(MAX_NAMED_REFS * length);
        let refused_as_too_large =
            matches!(&refused, Err(ScmError::Read(why)) if *why == too_large);
        assert!(
            refused.is_err() && refused_as_too_large != starts,
            "{refused:?}"
        );
    }

    #[test]
    fn an_engine_refuses_names_past_what_one_job_carries() {
        let (_dir, repo, _) = repository();
        let name = "a".repeat(MAX_NAMED_REF_BYTES + 1);
        let job = Job::NamedRefs {
            repository: Checked::worktree(&repo).unwrap(),
            names: [Some(name.clone()), None],
        };

        let refused = answer(job).map(drop);

        let too_large = names_too_large(name.len());
        assert!(
            matches!(&refused, Err(ScmError::Read(why)) if *why == too_large),
            "{refused:?}"
        );
    }

    fn state(upstream: usize, ahead: usize) -> BranchState {
        BranchState {
            name: String::new(),
            kind: RefKind::Branch,
            upstream: Some(Divergence {
                name: String::new(),
                ahead: upstream,
                behind: upstream,
            }),
            base: Some(BaseState::Unmerged { ahead }),
        }
    }

    fn branches(states: Vec<BranchState>, refs: usize) -> BranchesRead {
        BranchesRead {
            refs: Refs {
                branches: names(refs),
                ..Refs::default()
            },
            upstream: None,
            states: BranchStates {
                default: None,
                branches: states,
                truncated: false,
            },
        }
    }

    fn stash(index: usize) -> Stash {
        Stash {
            index,
            id: FIRST.to_owned(),
            message: String::new(),
            branch: None,
            committed: 0,
        }
    }

    /// Once the remote branches fill the answer, no tag is listed after them.
    #[test]
    fn refs_past_the_most_one_answer_lists_are_cut_in_order() {
        let refs = listed_refs(Refs {
            branches: names(2),
            remotes: names(MAX_LISTED_REFS),
            tags: names(1),
            ..Refs::default()
        });
        assert!(refs.truncated);
        assert_eq!(
            (refs.branches.len(), refs.remotes.len(), refs.tags.len()),
            (2, MAX_LISTED_REFS - 2, 0)
        );
    }

    /// Once a name does not fit, no shorter one after it is listed in its place.
    #[test]
    fn refs_past_the_bytes_one_answer_holds_are_cut() {
        let long = target("r".repeat(MAX_REFS_BYTES / 2));
        let refs = listed_refs(Refs {
            branches: vec![long.clone(), long],
            tags: names(1),
            ..Refs::default()
        });
        assert!(refs.truncated);
        assert_eq!((refs.branches.len(), refs.tags.len()), (1, 0));
    }

    #[test]
    fn refs_that_fit_are_listed_whole() {
        let refs = listed_refs(Refs {
            branches: names(3),
            tags: names(3),
            ..Refs::default()
        });
        assert!(!refs.truncated);
        assert_eq!(refs.tags.len(), 3);
    }

    #[test]
    fn branches_past_the_most_one_answer_lists_are_cut() {
        let states = listed_states(BranchStates {
            branches: vec![state(0, 0); MAX_LISTED_REFS + 1],
            ..BranchStates::default()
        });
        assert!(states.truncated);
        assert_eq!(states.branches.len(), MAX_LISTED_REFS);
    }

    #[test]
    fn answers_within_their_bounds_are_taken() {
        let counted = MAX_DIVERGENCE + 1;
        assert!(
            checked_refs(Refs {
                branches: names(MAX_LISTED_REFS),
                ..Refs::default()
            })
            .is_ok()
        );
        assert!(checked_branches(branches(vec![state(counted, counted)], MAX_LISTED_REFS)).is_ok());
        assert!(checked_stashes((0..MAX_LISTED_STASHES).map(stash).collect()).is_ok());
        assert!(checked_diverged(Some(apart(ASKED)), ASKED).is_ok());
        assert!(checked_mention(detail_listing(COMMIT_FILES)).is_ok());
        assert!(checked_log(logged(ASKED), ASKED).is_ok());
        assert!(checked_learned(learned(MAX_REMEMBERED_COMPARISONS)).is_ok());
        assert!(
            checked_logs(
                overview(ASKED, (1, 1), 1, MAX_PAGE_LINE_BYTES),
                &[1, 2],
                ASKED
            )
            .is_ok()
        );
    }

    /// Logs of `commits` commits and `unread` unread checkouts, each under `at`, each text
    /// `bytes` long.
    fn overview(commits: usize, at: (usize, usize), unread: usize, bytes: usize) -> Logs {
        let (repository, checkout) = at;
        let text = "a".repeat(bytes);
        Logs {
            commits: (0..commits)
                .map(|_| Logged {
                    repository,
                    checkout,
                    id: FIRST.to_owned(),
                    summary: text.clone(),
                    author: text.clone(),
                    committed: 0,
                })
                .collect(),
            unread: (0..unread)
                .map(|_| Unread {
                    repository,
                    checkout,
                    error: text.clone(),
                })
                .collect(),
        }
    }

    fn learned(count: usize) -> Vec<KnownApart> {
        let pair = KnownApart {
            left: FIRST.to_owned(),
            right: SECOND.to_owned(),
            edge: 0,
            apart: None,
        };
        vec![pair; count]
    }

    fn logged(count: usize) -> Vec<CommitSummary> {
        let summary = CommitSummary {
            id: FIRST.to_owned(),
            subject: String::new(),
            author: String::new(),
            committed_unix_seconds: 0,
        };
        vec![summary; count]
    }

    const ASKED: usize = 10;

    fn detail_listing(files: usize) -> CommitDetail {
        CommitDetail {
            id: FIRST.to_owned(),
            parents: Vec::new(),
            author_name: String::new(),
            author_email: String::new(),
            committed_unix_seconds: 0,
            subject: String::new(),
            body: String::new(),
            files: vec![
                CommitFile {
                    path: String::new(),
                    change: ChangeKind::Modified,
                };
                files
            ],
            files_truncated: false,
        }
    }

    fn apart(count: usize) -> Diverged {
        Diverged {
            head: FIRST.to_owned(),
            base: SECOND.to_owned(),
            ahead: count,
            behind: 0,
        }
    }

    #[test_case(|| checked_refs(Refs { tags: names(MAX_LISTED_REFS + 1), ..Refs::default() }).map(drop) ; "more_refs_than_one_answer_lists")]
    #[test_case(|| checked_named_refs(named(vec![found(RefKind::Tag, 0, None), found(RefKind::Tag, 1, None)]), &ASKED_NAMES, HashKind::Sha1).map(drop) ; "a_ref_not_named")]
    #[test_case(|| checked_named_refs(named(vec![found(RefKind::Remote, 0, None), found(RefKind::Remote, 0, Some(FIRST))]), &ASKED_NAMES, HashKind::Sha1).map(drop) ; "a_named_ref_listed_twice")]
    #[test_case(|| checked_named_refs(named_at("HEAD~1"), &ASKED_NAMES, HashKind::Sha1).map(drop) ; "a_named_ref_at_a_revision_expression")]
    #[test_case(|| checked_named_refs(named_at("--orphan"), &ASKED_NAMES, HashKind::Sha1).map(drop) ; "a_named_ref_at_an_option")]
    #[test_case(|| checked_named_refs(named_at(&FIRST[1..]), &ASKED_NAMES, HashKind::Sha1).map(drop) ; "a_named_ref_at_a_shortened_id")]
    #[test_case(|| checked_named_refs(named_at(&FIRST.repeat(2)), &ASKED_NAMES, HashKind::Sha1).map(drop) ; "a_named_ref_at_a_longer_id")]
    #[test_case(|| checked_named_refs(named_at(&FIRST.replace('1', "A")), &ASKED_NAMES, HashKind::Sha1).map(drop) ; "a_named_ref_at_an_uppercase_id")]
    #[test_case(|| checked_branches(branches(Vec::new(), MAX_LISTED_REFS + 1)).map(drop) ; "branches_listing_more_refs_than_one_answer_lists")]
    #[test_case(|| checked_branches(branches(vec![state(0, 0); MAX_LISTED_REFS + 1], 0)).map(drop) ; "more_branch_states_than_one_answer_lists")]
    #[test_case(|| checked_branches(branches(vec![BranchState { upstream: Some(Divergence { name: String::new(), ahead: MAX_DIVERGENCE + 2, behind: 0 }), ..state(0, 0) }], 0)).map(drop) ; "a_branch_further_ahead_of_its_upstream_than_counted")]
    #[test_case(|| checked_branches(branches(vec![state(0, MAX_DIVERGENCE + 2)], 0)).map(drop) ; "a_branch_further_from_the_default_than_counted")]
    #[test_case(|| checked_branches(branches(vec![BranchState { upstream: Some(Divergence { name: String::new(), ahead: 0, behind: MAX_DIVERGENCE + 2 }), ..state(0, 0) }], 0)).map(drop) ; "a_branch_further_behind_its_upstream_than_counted")]
    #[test_case(|| checked_stashes((0..=MAX_LISTED_STASHES).map(stash).collect()).map(drop) ; "more_stashes_than_one_answer_lists")]
    #[test_case(|| checked_stashes(vec![stash(0), stash(2)]).map(drop) ; "a_stash_out_of_its_place")]
    #[test_case(|| checked_diverged(Some(apart(ASKED + 1)), ASKED).map(drop) ; "a_divergence_counted_ahead_past_its_cap")]
    #[test_case(|| checked_diverged(Some(Diverged { behind: ASKED + 1, ..apart(0) }), ASKED).map(drop) ; "a_divergence_counted_behind_past_its_cap")]
    #[test_case(|| checked_mention(detail_listing(COMMIT_FILES + 1)).map(drop) ; "a_mention_listing_more_files_than_it_shows")]
    #[test_case(|| checked_log(logged(ASKED + 1), ASKED).map(drop) ; "a_mention_log_longer_than_asked")]
    #[test_case(|| checked_learned(learned(MAX_REMEMBERED_COMPARISONS + 1)).map(drop) ; "more_comparisons_learned_than_are_remembered")]
    #[test_case(|| checked_logs(overview(ASKED + 1, (0, 0), 0, 0), &[1], ASKED).map(drop) ; "more_logged_commits_than_asked")]
    #[test_case(|| checked_logs(overview(0, (0, 0), 2, 0), &[1], ASKED).map(drop) ; "more_unread_checkouts_than_asked")]
    #[test_case(|| checked_logs(overview(1, (1, 0), 0, 0), &[1], ASKED).map(drop) ; "a_commit_of_a_repository_not_asked_for")]
    #[test_case(|| checked_logs(overview(1, (0, 1), 0, 0), &[1], ASKED).map(drop) ; "a_commit_of_a_checkout_not_asked_for")]
    #[test_case(|| checked_logs(overview(0, (0, 1), 1, 0), &[1], ASKED).map(drop) ; "an_unread_checkout_not_asked_for")]
    #[test_case(|| checked_logs(overview(1, (0, 0), 0, MAX_PAGE_LINE_BYTES + 1), &[1], ASKED).map(drop) ; "a_logged_line_past_a_page_line")]
    #[test_case(|| checked_logs(overview(0, (0, 0), 1, MAX_PAGE_LINE_BYTES + 1), &[1], ASKED).map(drop) ; "a_reason_past_a_page_line")]
    fn an_answer_past_its_bounds_is_refused(checked: fn() -> Result<(), ScmError>) {
        assert!(matches!(checked(), Err(ScmError::Read(why)) if why == MALFORMED));
    }

    /// Why a checkout was not read is cut to a page line, however long the path it names.
    #[test]
    fn a_reason_a_checkout_was_not_read_is_cut() {
        let deep = Path::new("/").join("a/".repeat(MAX_PAGE_LINE_BYTES));
        let checked = Checked {
            git_dir: deep.clone(),
            common_dir: deep.clone(),
            workdir: Some(deep),
            sources: None,
        };

        let logs = logs_of(&[vec![checked]], ASKED);

        let [unread] = logs.unread.as_slice() else {
            panic!("{:?}", logs.unread);
        };
        assert!(
            unread.error.len() <= MAX_PAGE_LINE_BYTES,
            "{}",
            unread.error.len()
        );
        assert!(unread.error.ends_with(LINE_CUT), "{}", unread.error);
    }

    /// Listing every ref or stash entry walks files a repository can hold without bound, so it
    /// waits for a place past the one kept for reads a person waits on.
    #[test_case(|repository| Job::Refs { repository } ; "refs")]
    #[test_case(|repository| Job::NamedRefs { repository, names: [None, None] } ; "named_refs")]
    #[test_case(|repository| Job::Stashes { repository } ; "stashes")]
    fn a_listing_never_takes_the_place_kept_for_a_person(job: fn(Checked) -> Job) {
        let (_dir, repo, _) = repository();
        assert_eq!(job(Checked::worktree(&repo).unwrap()).class(), Class::Walk);
    }
}
