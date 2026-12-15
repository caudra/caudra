//! The git engine as the `caudra` binary runs it, the only place its limits hold: the engine's
//! own tests run it in their own process. The binary's engines read objects without gix's
//! allocation limit, as gix 0.92 does, so only the engine's own limits bound them.
#![cfg(debug_assertions)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::collections::HashSet;
use std::env;
use std::fs;
#[cfg(target_os = "linux")]
use std::fs::File;
use std::io::Write as _;
#[cfg(target_os = "linux")]
use std::iter;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use caudra_agent::tools::ToolContext;
use caudra_agent::tools::native::drawing::DrawingTool;
#[cfg(target_os = "linux")]
use caudra_agent::tools::registry::ToolFailure;
use caudra_agent::tools::registry::{Tool, ToolInvocation};
use caudra_agent::tools::test_support::stub_ctx;
use caudra_agent::{AgentMode, CancelToken};
use caudra_files::fs::confined::{MAX_FILE_BYTES, MAX_GRAPH_BYTES, Root};
use caudra_files::fs::tree::GitMark;
#[cfg(target_os = "linux")]
use caudra_files::scm::engine::MAX_ENGINES;
use caudra_files::scm::engine::{
    Checked, Class, ConflictRead, Engine, EntryAt, GRAPH_PAGE_LIMIT, INTERACTIVE_LIMITS, Limits,
    MAX_ENTRY_ASKS, MAX_MERGE_REGIONS, MERGE_LIMITS, MergePreview, REPOSITORY_CHANGED, SidesOf,
    WALK_LIMITS, start_from,
};
#[cfg(target_os = "linux")]
use caudra_files::scm::engine::{statuses_begun, statuses_waiting};
#[cfg(target_os = "linux")]
use caudra_files::scm::ops::{
    self, BranchRequest, DeleteBranchRequest, DeleteRemoteBranchRequest, DeleteTagRequest,
    GitOutput, OpsError, Ran, Runner, SwitchRequest, TagRequest,
};
use caudra_files::scm::repo::{
    BaseState, Choice, ConflictLabels, ConflictStages, Expected, HISTORY_PAGE_LIMIT, HistorySource,
    HunkAction, HunkEdit, LineRange, Ref, RefKind, Repo, Resolution, ScmError,
};
use gix::ObjectId;
use gix::fs::SharedPermissions;
use gix::index::entry::{Flags, Mode, Stage};
use gix::object::Kind;
use gix::objs::Write as _;
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;
use workcell_git::MAX_DELTA_CHAIN;
#[cfg(unix)]
use workcell_git::OpenError;
use workcell_git::testing::{Link, write_pack, write_pack_of};

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const MEBIBYTE: u64 = 1024 * 1024;
const TIP: &[u8] = b"tip";
#[cfg(target_os = "linux")]
const LINK: &[u8] = b"link";
/// Doublings that swell [`LINK`] to 32 MiB, which takes a few milliseconds to copy.
#[cfg(target_os = "linux")]
const SWOLLEN_DOUBLINGS: usize = 23;
const OBJECTS: &str = "objects";
/// The file, in the object directory, that names the other object directories a repository
/// borrows from.
const ALTERNATES: &str = "info/alternates";
#[cfg(unix)]
const MKFIFO: &str = "mkfifo";
/// An alternates file four times what [`SMALL`] lets the engine hold.
#[cfg(target_os = "linux")]
const OVERSIZED_ALTERNATES: u64 = 4 * SMALL_MEBIBYTES * MEBIBYTE;
const SMALL_BASE: u64 = 1024;
const SMALL_MEBIBYTES: u64 = 256;
/// A memory cap a test reaches in a moment.
const SMALL: Limits = Limits {
    time: INTERACTIVE_LIMITS.time,
    memory: SMALL_MEBIBYTES * MEBIBYTE,
};
/// A base twice what [`SMALL`] lets the engine hold.
const HUGE_BASE: u64 = 2 * SMALL_MEBIBYTES * MEBIBYTE;
const SHORT: Limits = Limits {
    time: Duration::from_secs(1),
    memory: INTERACTIVE_LIMITS.memory,
};
/// What a write's engine may take: [`SMALL`]'s memory and [`SHORT`]'s time.
const WRITE_LIMITS: Limits = Limits {
    time: SHORT.time,
    memory: SMALL.memory,
};
const WORKTREE_TEXT: &[u8] = b"worktree\n";
const INDEX: &str = "index";
const INDEX_LOCK: &str = "index.lock";
/// The time a job is given, its wait for a place included.
#[cfg(target_os = "linux")]
const GIVEN: Duration = Duration::from_secs(3);
/// Walks that hold the places for most of [`GIVEN`], more than [`TIME_LIMIT_GRACE`] of it.
#[cfg(target_os = "linux")]
const HOLDING: Limits = Limits {
    time: Duration::from_secs(2),
    memory: WALK_LIMITS.memory,
};
/// How long past its time limit a job may take to be refused, its start included.
const TIME_LIMIT_GRACE: Duration = Duration::from_secs(1);
/// How long a stopped job may take to end its engine: far less than its time limit.
#[cfg(target_os = "linux")]
const PROMPTLY: Duration = Duration::from_secs(5);
/// Jobs started at once: twice the engines that may run.
#[cfg(target_os = "linux")]
const FLOOD: usize = 2 * MAX_ENGINES;
/// Requests for a status made at once.
#[cfg(target_os = "linux")]
const STATUS_FLOOD: usize = 20;
/// The places a status or a walk may take: every one but the one kept for reads a person waits
/// on.
#[cfg(target_os = "linux")]
const UNRESERVED_PLACES: usize = MAX_ENGINES - 1;
/// How much more of its memory the asking process may hold at its peak once the engine is
/// refused: far less than [`HUGE_BASE`].
#[cfg(target_os = "linux")]
const PARENT_GROWTH: u64 = 64 * MEBIBYTE;
/// Set in this test binary's environment when it runs as the child of
/// [`the_engine_keeps_only_the_global_git_configuration_of_the_environment`].
const ENVIRONMENT_MARKER: &str = "CAUDRA_TEST_GIT_ENGINE_ENVIRONMENT";
const ENVIRONMENT_TEST: &str =
    "the_engine_keeps_only_the_global_git_configuration_of_the_environment";
/// Variables the asking process sets, with the value each, only the first two of which reach
/// the engine.
const GIT_VARIABLES: [(&str, &str); 4] = [
    ("GIT_CONFIG_GLOBAL", "/nonexistent/gitconfig"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_DIR", "/nonexistent/git"),
    ("GIT_CONFIG_COUNT", "0"),
];
const KEPT_GIT_VARIABLES: [&str; 2] = ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM"];
const GIT_PREFIX: &str = "GIT_";
#[cfg(target_os = "linux")]
const STANDARD_STREAMS: [&str; 3] = ["0", "1", "2"];
#[cfg(target_os = "linux")]
const PEAK_FIELD: &str = "VmHWM:";
#[cfg(target_os = "linux")]
const KIBIBYTE: u64 = 1024;
const GRAPH: &str = "people.cgraph";
const BASE_TEXT: &str = "base";
const MAIN_REF: &str = "refs/heads/main";
const HEAD_ON_MAIN: &str = "ref: refs/heads/main\n";
/// A commit of the empty tree, and a tag of it, as a delta rebuilds each in [`swollen`].
const SWOLLEN_COMMIT: &[u8] = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor A <a@caudra.invalid> 0 +0000\ncommitter A <a@caudra.invalid> 0 +0000\n\nswollen\n";
const SWOLLEN_TAG: &[u8] = b"object 4b825dc642cb6eb9a060e54bf8d69288fbee4904\ntype tree\ntag v1\ntagger A <a@caudra.invalid> 0 +0000\n\nswollen\n";
const TEXT: &str = "notes.txt";
const DRAWING: &str = "flow.excalidraw";
const DRAWN: &str = r#"{"type":"excalidraw","elements":[]}"#;
/// Where a status finds [`DRAWING`] staged as moved to, holding [`MOVED_TEXT`], near enough in
/// size to [`TIP`] that rename detection compares the two.
const MOVED: &str = "moved.excalidraw";
const MOVED_TEXT: &[u8] = b"tips";
const DIFF: &str = "diff";
const HEAD: &str = "HEAD";
const TAG: &str = "v1";
const TAG_REF: &str = "refs/tags/v1";
/// A commit id no repository holds.
#[cfg(target_os = "linux")]
const ABSENT_COMMIT: &str = "0000000000000000000000000000000000000000";
const TAGGER: &str = "tagger A <a@caudra.invalid> 0 +0000";
const SHALLOW: &str = "shallow";
const DOT_GIT: &str = ".git";
const SEPARATE_GIT_DIR: &str = "separate.git";
const MAIN: &str = "main";
const LINKED: &str = "linked";
const BORROWER: &str = "borrower";
const SUBMODULE: &str = "module";
const WORKTREES: &str = "worktrees";
const MODULES: &str = "modules";
const COMMON_DIR: &str = "commondir";
const GIT_DIR: &str = "gitdir";
const FILE_MODE: &str = "100644";
const MERGED: &str = "merged.txt";
const PARENT_TEXT: &str = "a\nb\n";
const OURS_TEXT: &str = "x\nb\n";
const THEIRS_TEXT: &str = "y\nb\n";
const OUR_LINE: &str = "o\n";
const THEIR_LINE: &str = "t\n";
/// The `caudra` binary whose engine [`measure_the_engine_latency`] times.
const MEASURED_BINARY: &str = "CAUDRA_MEASURED_BINARY";
/// The repository whose status [`measure_the_engine_latency`] times.
const MEASURED_REPOSITORY: &str = "CAUDRA_MEASURED_REPOSITORY";
const NOOP_RUNS: usize = 200;
const STATUS_RUNS: usize = 100;
const MEASURE_WARMUP: usize = 5;
const MILLIS_PER_SECOND: f64 = 1000.0;
const PERCENT: usize = 100;
const MEDIAN: usize = 50;
const P95: usize = 95;
const GIT: &str = "git";
/// The configuration every `git` these tests run starts from, so none of the user's reaches it.
const GIT_SETTINGS: [&str; 6] = [
    "-c",
    "user.name=A",
    "-c",
    "user.email=a@caudra.invalid",
    "-c",
    "init.defaultBranch=main",
];
const NO_GLOBAL_CONFIG: (&str, &str) = ("GIT_CONFIG_GLOBAL", "/dev/null");
const NO_SYSTEM_CONFIG: (&str, &str) = ("GIT_CONFIG_NOSYSTEM", "1");
/// Commits in a history whose graph takes a walk several times [`BRIEF`] to lay out.
const LONG_HISTORY: usize = 200_000;
/// A time limit far below what laying out [`LONG_HISTORY`] or rebuilding [`slow_chain`] takes, so
/// a job doing either ends at it however fast the machine.
const BRIEF: Limits = Limits {
    time: Duration::from_millis(50),
    memory: WALK_LIMITS.memory,
};
/// What a write's engine may take when it must end at its time limit: [`SMALL`]'s memory and
/// [`BRIEF`]'s time.
#[cfg(target_os = "linux")]
const BRIEF_WRITE_LIMITS: Limits = Limits {
    time: BRIEF.time,
    memory: SMALL.memory,
};
/// Every this many commits of [`LONG_HISTORY`] merges the one before its parent too.
const MERGE_EVERY: usize = 7;
/// Set in this test binary's environment when it runs as the child of
/// [`a_walk_outlives_the_process_that_asked_only_until_its_deadline`].
#[cfg(target_os = "linux")]
const ORPHANING_MARKER: &str = "CAUDRA_TEST_GIT_ENGINE_ORPHANING";
#[cfg(target_os = "linux")]
const ORPHANING_TEST: &str = "a_walk_outlives_the_process_that_asked_only_until_its_deadline";
/// How long an engine whose asking process is gone may run past its time limit.
#[cfg(target_os = "linux")]
const ORPHAN_GRACE: Duration = Duration::from_secs(5);
/// How often [`gone`] looks again for a process.
#[cfg(target_os = "linux")]
const GONE_POLL: Duration = Duration::from_millis(20);
#[cfg(target_os = "linux")]
const ZOMBIE: &str = "Z";
#[cfg(target_os = "linux")]
const PROCESSES: &str = "/proc";
#[cfg(target_os = "linux")]
const OWN_THREADS: &str = "/proc/self/task";
/// The file, in a thread's directory under [`OWN_THREADS`], that lists the children it started.
#[cfg(target_os = "linux")]
const CHILDREN: &str = "children";
/// The first commit of [`long_history`].
const ROOT_REF: &str = "refs/heads/root";
const ORIGIN: &str = "origin";
const CLONE: &str = "clone";
const FEATURE: &str = "feature";
const TOPIC: &str = "topic";
const ORIGIN_MAIN: &str = "origin/main";
const ORIGIN_MAIN_REF: &str = "refs/remotes/origin/main";
/// Commits a checkout makes past its upstream, and those its upstream makes past it.
const AHEAD: usize = 2;
const BEHIND: usize = 3;
/// Commits a shallow clone takes of its origin's history.
const SHALLOW_DEPTH: &str = "2";
const DIVERGENCE_CAP: usize = 1_000;
const SIGNATURES: &str =
    "author A <a@caudra.invalid> 0 +0000\ncommitter A <a@caudra.invalid> 0 +0000";

fn engine(limits: Limits) -> Engine {
    Engine::Binary(PathBuf::from(BINARY), limits)
}

/// The binary's engine with its memory capped as macOS caps it, in mimalloc's arena with no data
/// limit, so that cap is proved where these tests run.
#[cfg(target_os = "linux")]
fn arena(limits: Limits) -> Engine {
    Engine::Arena(PathBuf::from(BINARY), limits)
}

/// A repository whose objects hold a pack of `chain` over a zero blob of `base_size` bytes, the
/// id of the blob its last link rebuilds, and the places it was approved to read objects from.
struct Packed {
    _dir: TempDir,
    objects: PathBuf,
    repo: Repo,
    tip: String,
    approved: Vec<PathBuf>,
}

impl Packed {
    fn new(base_size: u64, chain: &[Link]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let objects = gix::init(dir.path()).unwrap().git_dir().join(OBJECTS);
        let tip = write_pack(&objects, base_size, chain).to_string();
        let repo = Repo::discover(dir.path()).unwrap();
        let approved = engine(INTERACTIVE_LIMITS)
            .object_sources(&repo, &never)
            .unwrap();
        Self {
            _dir: dir,
            objects,
            repo,
            tip,
            approved,
        }
    }

    fn read(&self, engine: &Engine) -> Result<Vec<u8>, ScmError> {
        engine.blob(&self.repo, &self.approved, &self.tip, &never)
    }

    fn alternates(&self) -> PathBuf {
        self.objects.join(ALTERNATES)
    }
}

/// A repository whose `HEAD` holds [`DRAWING`] as a blob that a delta rebuilds over a zero base
/// of `base_size` bytes, with a drawing in its worktree, for the agent's `drawing` tool to diff
/// against `HEAD` through the binary's engine.
struct Drawn {
    dir: TempDir,
}

impl Drawn {
    fn new(base_size: u64, chain: &[Link]) -> Self {
        start_from(PathBuf::from(BINARY), SMALL);
        let dir = tempfile::tempdir().unwrap();
        let repo = gix::init(dir.path()).unwrap();
        let blob = write_pack(&repo.git_dir().join(OBJECTS), base_size, chain);
        let mut tree = format!("{FILE_MODE} {DRAWING}\0").into_bytes();
        tree.extend(blob.as_bytes());
        let tree = repo.objects.write_buf(Kind::Tree, &tree).unwrap();
        let commit = format!("tree {tree}\n{SIGNATURES}\n\ndrawn\n");
        let commit = repo
            .objects
            .write_buf(Kind::Commit, commit.as_bytes())
            .unwrap();
        fs::write(repo.git_dir().join(HEAD), format!("{commit}\n")).unwrap();
        fs::write(dir.path().join(DRAWING), DRAWN).unwrap();
        Self { dir }
    }

    /// The repository, approved as a workbench approves its worktree.
    fn checked(&self) -> Checked {
        Checked::worktree(&Repo::discover(self.dir.path()).unwrap()).unwrap()
    }

    fn call(&self) -> Box<dyn ToolInvocation> {
        let path = self.dir.path().join(DRAWING);
        DrawingTool
            .parse(&json!({"action": DIFF, "path": path}))
            .unwrap()
    }
}

/// A chain the engine takes a while to rebuild, over half a second on a CI runner: [`LINK`]
/// doubled to [`SWOLLEN_DOUBLINGS`] times its size and back, over and over, up to
/// [`MAX_DELTA_CHAIN`] links, ending in `tip`.
#[cfg(target_os = "linux")]
fn slow_chain(tip: &'static [u8]) -> Vec<Link> {
    let swell =
        iter::once(Link::Insert(LINK)).chain(iter::repeat_n(Link::Double, SWOLLEN_DOUBLINGS));
    let mut chain: Vec<_> = swell.cycle().take(MAX_DELTA_CHAIN as usize - 1).collect();
    chain.push(Link::Insert(tip));
    chain
}

/// A session's context for a tool call that `cancel` stops.
fn context(cancel: CancelToken) -> ToolContext {
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.cancel = cancel;
    ctx
}

fn never() -> bool {
    false
}

/// The children of this process at one moment, those ended but not yet waited for included. Each
/// thread lists its own, and one may wait for a child and start the next between two threads'
/// lists, so only the children still there once every list is read count.
#[cfg(target_os = "linux")]
fn children() -> usize {
    let listed: HashSet<String> = fs::read_dir(OWN_THREADS)
        .unwrap()
        .map(|task| fs::read_to_string(task.unwrap().path().join(CHILDREN)).unwrap_or_default())
        .flat_map(|children| {
            children
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    listed
        .iter()
        .filter(|child| Path::new(PROCESSES).join(child).exists())
        .count()
}

/// The most memory this process has held at once.
#[cfg(target_os = "linux")]
fn peak_memory() -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with(PEAK_FIELD))
        .unwrap();
    let kibibytes: u64 = line[PEAK_FIELD.len()..]
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .unwrap();
    kibibytes * KIBIBYTE
}

#[test_case(engine(INTERACTIVE_LIMITS) ; "as_this_system_caps_it")]
#[cfg_attr(target_os = "linux", test_case(arena(INTERACTIVE_LIMITS) ; "as_macos_caps_it"))]
fn a_blob_reads_through_the_binarys_engine(engine: Engine) {
    assert_eq!(
        Packed::new(SMALL_BASE, &[Link::Insert(TIP)])
            .read(&engine)
            .unwrap(),
        TIP
    );
}

/// A small blob stored as a delta over a base past the memory cap ends the engine that rebuilds
/// it, never the process that asked, which goes on to start the next.
#[test_case(engine(SMALL) ; "as_this_system_caps_it")]
#[cfg_attr(target_os = "linux", test_case(arena(SMALL) ; "as_macos_caps_it"))]
fn a_blob_rebuilt_past_the_memory_cap_is_refused(engine: Engine) {
    let packed = Packed::new(HUGE_BASE, &[Link::Insert(TIP)]);
    #[cfg(target_os = "linux")]
    let peak = peak_memory();
    let read = packed.read(&engine);
    assert!(
        matches!(read, Err(ScmError::MemoryLimit(SMALL_MEBIBYTES))),
        "{read:?}"
    );
    #[cfg(target_os = "linux")]
    assert!(peak_memory() < peak + PARENT_GROWTH);
    engine.noop().unwrap();
}

#[test]
fn a_blob_past_the_longest_delta_chain_is_refused_before_it_is_rebuilt() {
    let chain = vec![Link::Insert(TIP); MAX_DELTA_CHAIN as usize + 1];
    assert!(matches!(
        Packed::new(SMALL_BASE, &chain).read(&engine(INTERACTIVE_LIMITS)),
        Err(ScmError::DeltaChainTooLong)
    ));
}

/// A repository whose `HEAD` holds `bytes` as the file `name`, and that commit's id.
fn committed_file(name: &str, bytes: &[u8]) -> (TempDir, ObjectId) {
    let dir = tempfile::tempdir().unwrap();
    let repo = gix::init(dir.path()).unwrap();
    let blob = repo.objects.write_buf(Kind::Blob, bytes).unwrap();
    let mut tree = format!("{FILE_MODE} {name}\0").into_bytes();
    tree.extend(blob.as_bytes());
    let tree = repo.objects.write_buf(Kind::Tree, &tree).unwrap();
    let commit = format!("tree {tree}\n{SIGNATURES}\n\ncommitted\n");
    let commit = repo
        .objects
        .write_buf(Kind::Commit, commit.as_bytes())
        .unwrap();
    fs::write(repo.git_dir().join(HEAD), format!("{commit}\n")).unwrap();
    (dir, commit)
}

/// A file at a revision reads through the binary's engine, held to an interactive read's limits,
/// up to the limit of its kind: a `.cgraph` graph's, which is past any other file's.
#[test_case(GRAPH, MAX_GRAPH_BYTES => true ; "a_graph_at_its_limit")]
#[test_case(GRAPH, MAX_GRAPH_BYTES + 1 => false ; "a_graph_past_its_limit")]
#[test_case(TEXT, MAX_FILE_BYTES => true ; "a_file_at_its_limit")]
#[test_case(TEXT, MAX_FILE_BYTES + 1 => false ; "a_file_past_its_limit")]
fn a_file_at_a_revision_reads_up_to_the_limit_of_its_kind(name: &str, size: u64) -> bool {
    let (dir, _) = committed_file(name, &vec![b'a'; size as usize]);
    let engine = engine(INTERACTIVE_LIMITS);
    let repository = engine.locate(dir.path(), &never).unwrap();
    match engine.revision_bytes(&repository, HEAD, name, &never) {
        Ok(bytes) => bytes.map(|bytes| bytes.len() as u64) == Some(size),
        Err(ScmError::TooLarge) => false,
        Err(error) => panic!("{error:?}"),
    }
}

#[test]
fn a_files_history_is_walked_in_the_binarys_engine() {
    let (dir, commit) = committed_file(GRAPH, TIP);
    let engine = engine(WALK_LIMITS);
    let repository = engine.locate(dir.path(), &never).unwrap();
    let log = engine
        .file_log(&repository, GRAPH, 0, HISTORY_PAGE_LIMIT, &never)
        .unwrap();
    let ids: Vec<String> = log
        .revisions
        .into_iter()
        .map(|revision| revision.commit.id)
        .collect();
    assert_eq!(ids, [commit.to_string()]);
    assert_eq!(log.next, None);
}

/// The agent's diff of a drawing against a revision whose blob rebuilds past the memory cap is
/// refused with that cap, and the asking process, which never held the base, starts the next
/// engine.
#[test]
fn a_drawing_diff_against_a_revision_rebuilt_past_the_memory_cap_is_refused() {
    let drawn = Drawn::new(HUGE_BASE, &[Link::Insert(TIP)]);
    #[cfg(target_os = "linux")]
    let peak = peak_memory();
    let refused = smol::block_on(drawn.call().execute(&context(CancelToken::none())));
    assert_eq!(
        refused.output.unwrap_err(),
        ScmError::MemoryLimit(SMALL_MEBIBYTES).to_string()
    );
    #[cfg(target_os = "linux")]
    assert!(peak_memory() < peak + PARENT_GROWTH);
    Engine::current().noop().unwrap();
}

/// The sides of [`DRAWING`] before and after `HEAD`, as a workbench's diff of that commit reads
/// them.
fn commit_sides(engine: &Engine, repository: &Checked) -> Result<(), ScmError> {
    let sides = SidesOf::Commit {
        revision: HEAD.to_owned(),
        path: DRAWING.to_owned(),
        from: None,
    };
    engine.sides(repository, sides, None, &never).map(drop)
}

/// [`DRAWING`] as merging `HEAD` into itself leaves it, as a workbench's merge preview reads it.
fn merge_preview(engine: &Engine, repository: &Checked) -> Result<(), ScmError> {
    let preview = MergePreview {
        base: HEAD.to_owned(),
        head: HEAD.to_owned(),
        path: DRAWING.to_owned(),
        from: None,
        labels: ConflictLabels::default(),
    };
    engine.merge_preview(repository, preview, &never).map(drop)
}

/// The sides of [`DRAWING`] staged as deleted, as a terminal workbench's diff of that change
/// reads them.
fn staged_change_sides(engine: &Engine, repository: &Checked) -> Result<(), ScmError> {
    let sides = SidesOf::Change {
        relative: DRAWING.to_owned(),
        from: None,
        staged: true,
    };
    engine.sides(repository, sides, None, &never).map(drop)
}

/// The worktree's status once [`MOVED`] alone is staged, whose rename detection reads the
/// [`DRAWING`] `HEAD` holds to tell whether it moved there, as a workbench's status reads it.
#[expect(
    clippy::disallowed_methods,
    reason = "a test fixture opens the repository to write what the test reads"
)]
fn moved_status(engine: &Engine, repository: &Checked) -> Result<(), ScmError> {
    let repo = gix::open(repository.workdir().unwrap()).unwrap();
    let moved = repo.objects.write_buf(Kind::Blob, MOVED_TEXT).unwrap();
    let state = gix::index::State::new(repo.object_hash());
    let mut index = gix::index::File::from_state(state, repo.index_path());
    index.dangerously_push_entry(
        Default::default(),
        moved,
        Flags::empty(),
        Mode::FILE,
        MOVED.into(),
    );
    index
        .write(Default::default(), SharedPermissions::Umask)
        .unwrap();
    engine.status(repository, &never).map(drop)
}

/// A workbench's read of a file whose revision rebuilds past the memory cap is refused with that
/// cap, and the asking process, which never held the base, starts the next engine.
#[test_case(commit_sides ; "a_commits_sides")]
#[test_case(merge_preview ; "a_merge_preview")]
#[test_case(staged_change_sides ; "a_staged_changes_sides")]
#[test_case(moved_status ; "a_status_detecting_a_move")]
fn a_workbench_read_rebuilt_past_the_memory_cap_is_refused(
    read: fn(&Engine, &Checked) -> Result<(), ScmError>,
) {
    let drawn = Drawn::new(HUGE_BASE, &[Link::Insert(TIP)]);
    let engine = engine(SMALL);
    #[cfg(target_os = "linux")]
    let peak = peak_memory();
    let refused = read(&engine, &drawn.checked());
    assert!(
        matches!(refused, Err(ScmError::MemoryLimit(SMALL_MEBIBYTES))),
        "{refused:?}"
    );
    #[cfg(target_os = "linux")]
    assert!(peak_memory() < peak + PARENT_GROWTH);
    engine.noop().unwrap();
}

/// A worktree of a [`committed`] repository holding the untracked file [`TEXT`], approved as a
/// workbench approves it.
fn untracked() -> (TempDir, Checked) {
    let (dir, _, _) = committed();
    fs::write(dir.path().join(TEXT), TIP).unwrap();
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    (dir, checked)
}

/// Walks that hold every place past the one kept for reads a person waits on, until `end` is
/// set, waited for until they took them.
#[cfg(target_os = "linux")]
fn held_places<'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    engine: &'scope Engine,
    end: &'scope AtomicBool,
) -> Vec<thread::ScopedJoinHandle<'scope, Result<(), ScmError>>> {
    let walks = (0..UNRESERVED_PLACES)
        .map(|_| scope.spawn(|| engine.spin(Class::Walk, &|| end.load(Ordering::Relaxed))))
        .collect();
    while children() < UNRESERVED_PLACES {
        thread::yield_now();
    }
    walks
}

/// A worktree's status reads through the binary's engine.
#[test]
fn a_status_reads_through_the_binarys_engine() {
    let (dir, checked) = untracked();
    let read = engine(INTERACTIVE_LIMITS).status(&checked, &never).unwrap();
    let listed: Vec<_> = read
        .changes
        .iter()
        .map(|change| (change.relative.as_str(), change.mark, change.staged))
        .collect();
    assert_eq!(listed, [(TEXT, GitMark::Untracked, false)]);
    assert_eq!(read.changes[0].path, dir.path().join(TEXT));
    assert!(!read.truncated);
    assert_eq!(read.operation, None);
}

/// A read of more entries than one job asks for runs its jobs within one time limit together:
/// once the first job and what was done with its answer took all of it, no further job starts.
#[test]
fn entries_read_by_several_jobs_share_one_time_limit() {
    let (_dir, checked) = untracked();
    let asks = vec![(EntryAt::Index, TEXT); MAX_ENTRY_ASKS + 1];

    let read = engine(SHORT).entries_each(&checked, None, &asks, None, &never, |_| {
        thread::sleep(SHORT.time);
        Ok::<_, ScmError>(())
    });

    assert!(
        matches!(read, Err(ScmError::TimeLimit(seconds)) if seconds == SHORT.time.as_secs()),
        "{read:?}"
    );
}

/// Requests for one worktree's status made while every place a status may take is held all
/// wait for the one read that runs once a place frees.
#[cfg(target_os = "linux")]
#[test]
fn concurrent_statuses_of_one_worktree_share_one_read() {
    let (_dir, checked) = untracked();
    let engine = engine(INTERACTIVE_LIMITS);
    let end = AtomicBool::new(false);
    let (begun_while_held, reads) = thread::scope(|scope| {
        let walks = held_places(scope, &engine, &end);
        let statuses: Vec<_> = (0..STATUS_FLOOD)
            .map(|_| scope.spawn(|| engine.status(&checked, &never)))
            .collect();
        while statuses_waiting(&checked).unwrap() < STATUS_FLOOD {
            thread::yield_now();
        }
        let begun_while_held = statuses_begun();
        end.store(true, Ordering::Relaxed);
        for walk in walks {
            walk.join().unwrap().unwrap_err();
        }
        let reads: Vec<_> = statuses
            .into_iter()
            .map(|status| status.join().unwrap().unwrap())
            .collect();
        (begun_while_held, reads)
    });
    assert_eq!(begun_while_held, 0);
    assert_eq!(statuses_begun(), 1);
    assert!(reads.iter().all(|read| Arc::ptr_eq(read, &reads[0])));
    assert_eq!(statuses_waiting(&checked).unwrap(), 0);
}

/// Statuses of many worktrees made while walks hold every place a status may take leave the
/// place kept for reads a person waits on to a diff, and give up as busy rather than wait on.
#[cfg(target_os = "linux")]
#[test]
fn a_status_flood_never_keeps_a_diff_waiting() {
    let worktrees: Vec<_> = (0..STATUS_FLOOD).map(|_| untracked()).collect();
    let (diffed, _) = committed_file(TEXT, TIP);
    let diffed = Checked::worktree(&Repo::discover(diffed.path()).unwrap()).unwrap();
    let engine = engine(INTERACTIVE_LIMITS);
    let end = AtomicBool::new(false);
    let (diff, begun_by_diff, statuses) = thread::scope(|scope| {
        let walks = held_places(scope, &engine, &end);
        let statuses: Vec<_> = worktrees
            .iter()
            .map(|(_, checked)| scope.spawn(|| engine.status(checked, &never)))
            .collect();
        let waiting = || -> usize {
            worktrees
                .iter()
                .map(|(_, checked)| statuses_waiting(checked).unwrap())
                .sum()
        };
        while waiting() < STATUS_FLOOD {
            thread::yield_now();
        }
        let diff = engine.revision_bytes(&diffed, HEAD, TEXT, &never);
        let begun_by_diff = statuses_begun();
        let statuses: Vec<_> = statuses
            .into_iter()
            .map(|status| status.join().unwrap())
            .collect();
        end.store(true, Ordering::Relaxed);
        for walk in walks {
            walk.join().unwrap().unwrap_err();
        }
        (diff, begun_by_diff, statuses)
    });
    assert_eq!(diff.unwrap().as_deref(), Some(TIP));
    assert_eq!(begun_by_diff, 0);
    for status in statuses {
        assert!(matches!(status, Err(ScmError::Busy)), "{status:?}");
    }
}

/// The milliseconds `runs` calls of `run` each took, after [`MEASURE_WARMUP`] untimed ones.
fn timed(runs: usize, mut run: impl FnMut()) -> Vec<f64> {
    for _ in 0..MEASURE_WARMUP {
        run();
    }
    (0..runs)
        .map(|_| {
            let started = Instant::now();
            run();
            started.elapsed().as_secs_f64() * MILLIS_PER_SECOND
        })
        .collect()
}

/// Prints the median, the 95th percentile and the extremes of `ms`.
fn report(label: &str, mut ms: Vec<f64>) {
    ms.sort_by(f64::total_cmp);
    let at = |percent: usize| ms[(ms.len() * percent / PERCENT).min(ms.len() - 1)];
    println!(
        "| {label} | {} | {:.1} | {:.1} | {:.1} | {:.1} |",
        ms.len(),
        at(MEDIAN),
        at(P95),
        ms[0],
        ms[ms.len() - 1]
    );
}

/// Times a job that does nothing, and the workbench's status of a repository read in the
/// engine against the same reads in this process. The engine is the `caudra` binary
/// [`MEASURED_BINARY`] names, else this build's; the repository is the one
/// [`MEASURED_REPOSITORY`] names, else this checkout. Run it with
/// `CAUDRA_MEASURED_BINARY=$PWD/target/release/caudra cargo nextest run -p caudra --test git_engine --run-ignored only --no-capture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_the_engine_latency() {
    let binary = env::var(MEASURED_BINARY).unwrap_or_else(|_| BINARY.to_owned());
    let root = env::var(MEASURED_REPOSITORY).unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").into());
    let engine = Engine::Binary(PathBuf::from(binary), INTERACTIVE_LIMITS);
    let repo = Repo::discover(Path::new(&root)).unwrap();
    let checked = Checked::worktree(&repo).unwrap();
    println!(
        "{} changes | runs | p50 ms | p95 ms | min ms | max ms |",
        Engine::InProcess
            .status(&checked, &never)
            .unwrap()
            .changes
            .len()
    );
    report("no-op job", timed(NOOP_RUNS, || engine.noop().unwrap()));
    report(
        "status in the engine",
        timed(STATUS_RUNS, || {
            drop(engine.status(&checked, &never).unwrap())
        }),
    );
    report(
        "status in this process",
        timed(STATUS_RUNS, || {
            drop(Engine::InProcess.status(&checked, &never).unwrap())
        }),
    );
}

/// A repository whose `HEAD` is a commit of an empty tree, and that commit's id.
fn committed() -> (TempDir, gix::Repository, String) {
    let dir = tempfile::tempdir().unwrap();
    let (repo, commit) = committed_at(dir.path());
    (dir, repo, commit)
}

/// [`committed`] at `path`.
fn committed_at(path: &Path) -> (gix::Repository, String) {
    let repo = gix::init(path).unwrap();
    let tree = repo.objects.write_buf(Kind::Tree, b"").unwrap();
    let commit = format!("tree {tree}\n{SIGNATURES}\n\ncommitted\n");
    let commit = repo
        .objects
        .write_buf(Kind::Commit, commit.as_bytes())
        .unwrap();
    fs::write(repo.git_dir().join(HEAD), format!("{commit}\n")).unwrap();
    (repo, commit.to_string())
}

/// A checkout in `root` and the commit at its `HEAD`.
type Checkout = (PathBuf, String);

/// A worktree linked to a [`committed`] repository, as `git worktree add --detach` makes one.
fn linked_worktree(root: &Path) -> Checkout {
    let (repo, commit) = committed_at(&root.join(MAIN));
    let private = repo.git_dir().join(WORKTREES).join(LINKED);
    let worktree = root.join(LINKED);
    fs::create_dir_all(&private).unwrap();
    fs::create_dir_all(&worktree).unwrap();
    fs::write(private.join(HEAD), format!("{commit}\n")).unwrap();
    fs::write(private.join(COMMON_DIR), "../..\n").unwrap();
    let dot_git = worktree.join(DOT_GIT);
    fs::write(private.join(GIT_DIR), format!("{}\n", dot_git.display())).unwrap();
    fs::write(&dot_git, format!("gitdir: {}\n", private.display())).unwrap();
    (worktree, commit)
}

/// A [`committed`] repository checked out as a submodule of another, its git directory kept in
/// the other's, as `git submodule add` leaves it.
fn submodule(root: &Path) -> Checkout {
    gix::init(root).unwrap();
    let worktree = root.join(SUBMODULE);
    let (_, commit) = committed_at(&worktree);
    let modules = root.join(DOT_GIT).join(MODULES);
    fs::create_dir_all(&modules).unwrap();
    fs::rename(worktree.join(DOT_GIT), modules.join(SUBMODULE)).unwrap();
    fs::write(
        worktree.join(DOT_GIT),
        format!("gitdir: ../.git/{MODULES}/{SUBMODULE}\n"),
    )
    .unwrap();
    (worktree, commit)
}

/// A repository whose `HEAD` is a commit it holds only through its alternates, which name the
/// objects of a [`committed`] one.
fn borrowing(root: &Path) -> Checkout {
    let (lender, commit) = committed_at(&root.join(MAIN));
    let worktree = root.join(BORROWER);
    let repo = gix::init(&worktree).unwrap();
    let alternates = repo.git_dir().join(OBJECTS).join(ALTERNATES);
    fs::create_dir_all(alternates.parent().unwrap()).unwrap();
    let lent = lender.git_dir().join(OBJECTS);
    fs::write(alternates, format!("{}\n", lent.display())).unwrap();
    fs::write(repo.git_dir().join(HEAD), format!("{commit}\n")).unwrap();
    (worktree, commit)
}

/// A checkout laid out as git lays out each of these reads its commits through its engine,
/// whether its repository was approved by the asking process or located by the engine.
#[test_case(linked_worktree ; "linked_worktree")]
#[test_case(submodule ; "submodule")]
#[test_case(borrowing ; "repository_borrowing_objects")]
fn a_checkout_reads_its_commits_through_its_engine(checkout: fn(&Path) -> Checkout) {
    let dir = tempfile::tempdir().unwrap();
    let (worktree, commit) = checkout(dir.path());
    let engine = engine(INTERACTIVE_LIMITS);
    let approved = Checked::worktree(&Repo::discover(&worktree).unwrap()).unwrap();
    let located = engine.locate(&worktree, &never).unwrap();
    for checked in [approved, located] {
        let read = engine.commit(&checked, &commit, &never).unwrap();
        assert_eq!(read.commit.id, commit);
    }
}

/// A commit's page reads the annotated tags naming the commit, and whether it sits at a shallow
/// clone's edge, in its engine.
#[test]
fn a_commits_refs_and_edge_are_read_in_its_engine() {
    let (dir, repo, commit) = committed();
    let tag = format!("object {commit}\ntype commit\ntag {TAG}\n{TAGGER}\n\ntagged\n");
    let tag = repo.objects.write_buf(Kind::Tag, tag.as_bytes()).unwrap();
    fs::write(repo.git_dir().join(TAG_REF), format!("{tag}\n")).unwrap();
    fs::write(repo.git_dir().join(SHALLOW), format!("{commit}\n")).unwrap();
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    let read = engine(INTERACTIVE_LIMITS)
        .commit(&checked, &commit, &never)
        .unwrap();
    let tagged = Ref {
        kind: RefKind::Tag,
        name: TAG.to_owned(),
    };
    assert_eq!((read.refs, read.boundary), (vec![tagged], true));
}

/// A repository of three commits of [`MERGED`]: one holding `parent`, and two on top of it
/// holding `ours` and `theirs`, and the ids of those two.
fn diverged(parent: &str, ours: &str, theirs: &str) -> (TempDir, [String; 2]) {
    let dir = tempfile::tempdir().unwrap();
    let repo = gix::init(dir.path()).unwrap();
    let commit = |text: &str, parents: &[String]| {
        let blob = repo.objects.write_buf(Kind::Blob, text.as_bytes()).unwrap();
        let mut tree = format!("{FILE_MODE} {MERGED}\0").into_bytes();
        tree.extend(blob.as_bytes());
        let tree = repo.objects.write_buf(Kind::Tree, &tree).unwrap();
        let parents: String = parents.iter().map(|id| format!("parent {id}\n")).collect();
        let commit = format!("tree {tree}\n{parents}{SIGNATURES}\n\ndiverged\n");
        repo.objects
            .write_buf(Kind::Commit, commit.as_bytes())
            .unwrap()
            .to_string()
    };
    let parent = commit(parent, &[]);
    let ours = commit(ours, std::slice::from_ref(&parent));
    let theirs = commit(theirs, &[parent]);
    fs::write(repo.git_dir().join(HEAD), format!("{ours}\n")).unwrap();
    (dir, [ours, theirs])
}

/// [`MERGED`] as merging the second of `heads` into the first in the repository at `dir` leaves
/// it, read in its engine.
fn previewed(dir: &TempDir, [base, head]: [String; 2]) -> Result<ConflictRead, ScmError> {
    let preview = MergePreview {
        base,
        head,
        path: MERGED.to_owned(),
        from: None,
        labels: ConflictLabels::default(),
    };
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    engine(MERGE_LIMITS).merge_preview(&checked, preview, &never)
}

/// A conflicted file's sides are merged as text in their engine, which answers with the regions
/// and the result of that merge.
#[test]
fn a_conflicts_merge_is_worked_out_in_its_engine() {
    let (dir, heads) = diverged(PARENT_TEXT, OURS_TEXT, THEIRS_TEXT);
    let merge = previewed(&dir, heads).unwrap().merge.expect("a merge");
    let regions = json!([
        { "kind": "conflict", "base": [0, 1], "ours": [0, 1], "theirs": [0, 1], "result": [0, 1] },
        { "kind": "unchanged", "base": [1, 2], "ours": [1, 2], "theirs": [1, 2], "result": [1, 2] },
    ]);
    assert_eq!(
        (json!(merge.regions), merge.auto_result.as_str()),
        (regions, PARENT_TEXT)
    );
}

/// A path a merge stopped on reads each of its three stages, and how they merge, through its
/// engine, which sends each as a file of its own.
#[test]
fn a_conflicts_three_stages_are_read_in_its_engine() {
    let (dir, _) = diverged(PARENT_TEXT, OURS_TEXT, THEIRS_TEXT);
    let repo = Repo::discover(dir.path()).unwrap();
    repo.record_conflict(
        MERGED,
        [Some(PARENT_TEXT), Some(OURS_TEXT), Some(THEIRS_TEXT)],
    )
    .unwrap();
    let checked = Checked::worktree(&repo).unwrap();
    let read = engine(INTERACTIVE_LIMITS)
        .conflict_sides(&checked, MERGED, &never)
        .unwrap()
        .expect("a conflict");
    let sides = [read.sides.base, read.sides.current, read.sides.incoming];
    let texts = [PARENT_TEXT, OURS_TEXT, THEIRS_TEXT].map(|text| Some(text.to_owned()));
    let merge = read.merge.expect("a merge");
    assert_eq!((sides, merge.auto_result.as_str()), (texts, PARENT_TEXT));
}

/// A merge whose sides differ in more places than a merge answers with is refused in its engine.
#[test]
fn a_merge_past_the_most_regions_it_answers_with_is_refused() {
    let lines: Vec<String> = (0..MAX_MERGE_REGIONS / 2 + 1)
        .map(|line| format!("{line}\n"))
        .collect();
    let parent = lines.concat();
    let ours: String = lines.iter().flat_map(|line| [line, OUR_LINE]).collect();
    let (dir, heads) = diverged(&parent, &ours, &format!("{THEIR_LINE}{parent}"));
    let refused = previewed(&dir, heads);
    assert!(
        matches!(refused, Err(ScmError::TooManyMergeRegions)),
        "{refused:?}"
    );
}

/// A checkout whose git directory lives elsewhere, named by its `.git` file with no
/// `core.worktree`, as `git init --separate-git-dir` makes one, reads its commits and ranges
/// through its engine.
#[test]
fn a_checkout_with_its_git_directory_elsewhere_reads_through_its_engine() {
    let (dir, _, commit) = committed();
    let elsewhere = tempfile::tempdir().unwrap();
    let git_dir = elsewhere.path().join(SEPARATE_GIT_DIR);
    fs::rename(dir.path().join(DOT_GIT), &git_dir).unwrap();
    fs::write(
        dir.path().join(DOT_GIT),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    let engine = engine(INTERACTIVE_LIMITS);
    assert_eq!(
        engine.commit(&checked, &commit, &never).unwrap().commit.id,
        commit
    );
    assert_eq!(
        engine
            .range_files(&checked, &commit, &commit, &never)
            .unwrap()
            .total,
        0
    );
}

/// A checkout whose `.git` file names another git directory since it was checked is refused.
#[test]
fn a_checkout_pointed_at_another_git_directory_since_it_was_checked_is_refused() {
    let (dir, _, commit) = committed();
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    let (other, _, _) = committed();
    fs::remove_dir_all(dir.path().join(DOT_GIT)).unwrap();
    fs::write(
        dir.path().join(DOT_GIT),
        format!("gitdir: {}\n", other.path().join(DOT_GIT).display()),
    )
    .unwrap();
    let refused = engine(INTERACTIVE_LIMITS).commit(&checked, &commit, &never);
    assert!(
        matches!(&refused, Err(ScmError::Read(why)) if why == REPOSITORY_CHANGED),
        "{refused:?}"
    );
}

/// A commit's page reads whether the commit sits at a shallow clone's edge in its engine, so a
/// shallow file that is a FIFO no one writes holds that engine to its time limit, never the
/// process that asked.
#[cfg(unix)]
#[test]
fn a_commits_shallow_edge_is_read_in_its_engine() {
    let (dir, repo, commit) = committed();
    let made = Command::new(MKFIFO)
        .arg(repo.git_dir().join(SHALLOW))
        .status()
        .unwrap();
    assert!(made.success(), "{made}");
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    let refused = engine(SHORT).commit(&checked, &commit, &never);
    assert!(
        matches!(refused, Err(ScmError::TimeLimit(seconds)) if seconds == SHORT.time.as_secs()),
        "{refused:?}"
    );
}

/// A diff cancelled while the engine reads the drawing's revision, before or after the call's
/// object stores were approved, ends that engine at once and waits for it. The revision takes
/// the engine a while to rebuild through a long chain of deltas.
#[cfg(target_os = "linux")]
#[test_case(false ; "before_its_object_stores_were_approved")]
#[test_case(true ; "once_its_object_stores_were_approved")]
fn a_cancelled_drawing_diff_ends_its_engine_at_once(approved_first: bool) {
    let drawn = Drawn::new(SMALL_BASE, &slow_chain(TIP));
    let (trigger, cancel) = CancelToken::new();
    let ctx = context(cancel);
    let call = drawn.call();
    if approved_first {
        smol::block_on(call.preflight(&ctx)).unwrap();
    }
    let ended = AtomicBool::new(false);
    let (refused, cancelled) = thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            while children() == 0 && !ended.load(Ordering::Relaxed) {
                thread::yield_now();
            }
            trigger.cancel();
            Instant::now()
        });
        let refused = smol::block_on(call.execute(&ctx));
        ended.store(true, Ordering::Relaxed);
        (refused, watcher.join().unwrap())
    });
    assert_eq!(refused.failure, Some(ToolFailure::Cancelled));
    assert_eq!(refused.output.unwrap_err(), ScmError::Cancelled.to_string());
    assert!(cancelled.elapsed() < PROMPTLY, "{:?}", cancelled.elapsed());
    assert_eq!(children(), 0);
}

/// A repository that borrows objects from another store since its stores were approved is
/// refused, though the store it borrows from now holds no object of its own.
#[test]
fn an_object_store_added_after_approval_is_refused() {
    let packed = Packed::new(SMALL_BASE, &[Link::Insert(TIP)]);
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(
        packed.alternates(),
        elsewhere.path().as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    assert!(matches!(
        packed.read(&engine(INTERACTIVE_LIMITS)),
        Err(ScmError::Read(why)) if why == REPOSITORY_CHANGED
    ));
}

/// An alternates file that is a FIFO no one writes is refused before the engine opens the
/// repository, so neither the engine nor the process that asked waits on it.
#[cfg(unix)]
#[test]
fn alternates_that_are_a_fifo_are_refused_at_once() {
    let packed = Packed::new(SMALL_BASE, &[Link::Insert(TIP)]);
    let made = Command::new(MKFIFO)
        .arg(packed.alternates())
        .status()
        .unwrap();
    assert!(made.success(), "{made}");
    let expected = OpenError::NotRegularFile(packed.alternates()).to_string();
    let engine = engine(SHORT);
    let started = Instant::now();
    let sources = engine.object_sources(&packed.repo, &never);
    let read = packed.read(&engine);
    for refused in [sources.map(drop), read.map(drop)] {
        assert!(
            matches!(&refused, Err(ScmError::Read(why)) if *why == expected),
            "{refused:?}"
        );
    }
    assert!(started.elapsed() < SHORT.time, "{:?}", started.elapsed());
}

/// An alternates file past the memory cap ends the engine that reads it, never swelling the
/// process that asked.
#[cfg(target_os = "linux")]
#[test]
fn alternates_past_the_memory_cap_never_reach_the_asking_process() {
    let packed = Packed::new(SMALL_BASE, &[Link::Insert(TIP)]);
    File::create(packed.alternates())
        .unwrap()
        .set_len(OVERSIZED_ALTERNATES)
        .unwrap();
    let engine = engine(SMALL);
    let peak = peak_memory();
    assert!(engine.object_sources(&packed.repo, &never).is_err());
    assert!(packed.read(&engine).is_err());
    assert!(peak_memory() < peak + PARENT_GROWTH);
}

#[test]
fn a_job_past_its_time_limit_is_refused_within_a_second_of_it() {
    let started = Instant::now();
    assert!(matches!(
        engine(SHORT).spin(Class::Interactive, &never),
        Err(ScmError::TimeLimit(seconds)) if seconds == SHORT.time.as_secs()
    ));
    assert!(
        started.elapsed() < SHORT.time + TIME_LIMIT_GRACE,
        "{:?}",
        started.elapsed()
    );
}

/// A request for an interactive job that asks for a merge's limits is held to an interactive
/// job's, which the engine tells from the job it reads.
#[test]
fn a_request_asking_past_its_jobs_class_is_held_to_the_class() {
    let held = engine(INTERACTIVE_LIMITS)
        .confined(&MERGE_LIMITS)
        .unwrap()
        .unwrap();
    assert_eq!(
        (held.time, held.memory),
        (INTERACTIVE_LIMITS.time, INTERACTIVE_LIMITS.memory)
    );
}

/// Twice as many jobs as engines may run, interactive and walks, never run more engines at once
/// than that. Each job either runs to its time limit or is refused as busy, and every engine is
/// waited for.
#[cfg(target_os = "linux")]
#[test]
fn a_flood_of_jobs_runs_no_more_engines_at_once_than_it_may() {
    let most = Mutex::new(0);
    let refusals = thread::scope(|scope| {
        let jobs: Vec<_> = (0..FLOOD)
            .map(|job| {
                let class = match job % 2 {
                    0 => Class::Interactive,
                    _ => Class::Walk,
                };
                scope.spawn(move || engine(SHORT).spin(class, &never).unwrap_err())
            })
            .collect();
        while !jobs.iter().all(|job| job.is_finished()) {
            let mut most = most.lock().unwrap();
            *most = children().max(*most);
        }
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    let most = most.into_inner().unwrap();
    assert!((1..=MAX_ENGINES).contains(&most), "{most}");
    for refusal in refusals {
        assert!(
            matches!(refusal, ScmError::TimeLimit(_) | ScmError::Busy),
            "{refusal}"
        );
    }
    assert_eq!(children(), 0);
}

/// A job stopped while its engine computes ends that engine at once and waits for it.
#[cfg(target_os = "linux")]
#[test]
fn a_stopped_job_ends_its_engine_at_once() {
    let stopped = Mutex::new(None);
    let stop = || {
        let mut stopped = stopped.lock().unwrap();
        if stopped.is_none() && children() > 0 {
            *stopped = Some(Instant::now());
        }
        stopped.is_some()
    };
    assert!(matches!(
        engine(INTERACTIVE_LIMITS).spin(Class::Interactive, &stop),
        Err(ScmError::Cancelled)
    ));
    let stopped = stopped.into_inner().unwrap().unwrap();
    assert!(stopped.elapsed() < PROMPTLY, "{:?}", stopped.elapsed());
    assert_eq!(children(), 0);
}

/// Runs `git` in `dir` with `args`, under [`GIT_SETTINGS`] and none of the user's configuration,
/// and answers what it wrote, trimmed.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new(GIT)
        .current_dir(dir)
        .envs([NO_GLOBAL_CONFIG, NO_SYSTEM_CONFIG])
        .args(GIT_SETTINGS)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A repository whose `main` holds [`LONG_HISTORY`] empty commits, every [`MERGE_EVERY`]th
/// merging another, and whose [`ROOT_REF`] names the first, written by `git fast-import` in one
/// pack.
fn long_history() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let mut stream = String::new();
    for mark in 1..=LONG_HISTORY {
        stream.push_str(&format!(
            "commit refs/heads/{MAIN}\nmark :{mark}\ncommitter A <a@caudra.invalid> {mark} +0000\ndata 0\n"
        ));
        if mark > 1 {
            stream.push_str(&format!("from :{}\n", mark - 1));
        }
        if mark > 2 && mark % MERGE_EVERY == 0 {
            stream.push_str(&format!("merge :{}\n", mark - 2));
        }
    }
    stream.push_str(&format!("reset {ROOT_REF}\nfrom :1\n"));
    let mut import = Command::new(GIT)
        .current_dir(dir.path())
        .envs([NO_GLOBAL_CONFIG, NO_SYSTEM_CONFIG])
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    import
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(import.wait().unwrap().success());
    dir
}

/// The first page of every branch's history of `dir`, as a workbench's graph reads it.
fn graph_page(engine: &Engine, dir: &Path) -> Result<(), ScmError> {
    let checked = Checked::worktree(&Repo::discover(dir).unwrap()).unwrap();
    engine
        .graph(&checked, &HistorySource::all(), 0, GRAPH_PAGE_LIMIT, &never)
        .map(drop)
}

/// A graph whose walk outlasts its time limit is refused within a second of that limit.
#[test]
fn a_graph_walk_past_its_time_limit_is_refused_within_a_second_of_it() {
    let dir = long_history();
    let started = Instant::now();
    let walked = graph_page(&engine(BRIEF), dir.path());
    assert!(
        matches!(walked, Err(ScmError::TimeLimit(seconds)) if seconds == BRIEF.time.as_secs()),
        "{walked:?}"
    );
    assert!(
        started.elapsed() < BRIEF.time + TIME_LIMIT_GRACE,
        "{:?}",
        started.elapsed()
    );
}

/// A graph asked for more commits than a page holds lays out one page and says where the next
/// starts.
#[test]
fn a_graph_page_never_holds_more_than_its_limit() {
    let dir = long_history();
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    let page = engine(WALK_LIMITS)
        .graph(
            &checked,
            &HistorySource::all(),
            0,
            HISTORY_PAGE_LIMIT,
            &never,
        )
        .unwrap();
    assert_eq!(page.history.commits.len(), GRAPH_PAGE_LIMIT);
    assert_eq!(page.history.next, Some(GRAPH_PAGE_LIMIT));
}

/// A divergence asked for within less time than a walk's limit, as automation asks for one, is
/// refused once that time passed.
#[test]
fn a_divergence_is_walked_only_within_the_time_given() {
    let dir = long_history();
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    let started = Instant::now();
    let walked = engine(WALK_LIMITS).diverged(&checked, ROOT_REF, LONG_HISTORY, BRIEF.time, &never);
    assert!(
        matches!(walked, Err(ScmError::TimeLimit(seconds)) if seconds == BRIEF.time.as_secs()),
        "{walked:?}"
    );
    assert!(
        started.elapsed() < BRIEF.time + TIME_LIMIT_GRACE,
        "{:?}",
        started.elapsed()
    );
}

/// A job given a time spends its wait for a place out of that time: once walks that held every
/// place end by their own limit, it runs only for what is left.
#[cfg(target_os = "linux")]
#[test]
fn a_wait_for_a_place_counts_against_the_time_given() {
    let holding = engine(HOLDING);
    let waiting = engine(WALK_LIMITS);
    let end = AtomicBool::new(false);
    let started = Instant::now();
    let spun = thread::scope(|scope| {
        let _held = held_places(scope, &holding, &end);
        waiting.spin_within(Class::Walk, GIVEN, &never)
    });
    assert!(matches!(spun, Err(ScmError::TimeLimit(_))), "{spun:?}");
    assert!(
        started.elapsed() < GIVEN + TIME_LIMIT_GRACE,
        "{:?}",
        started.elapsed()
    );
}

/// Whether the process `pid` is gone: ended and waited for, or ended and waiting to be.
#[cfg(target_os = "linux")]
fn gone(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, fields)| fields.starts_with(ZOMBIE))
    })
}

/// The children of the process `pid`.
#[cfg(target_os = "linux")]
fn children_of(pid: u32) -> Vec<String> {
    fs::read_dir(format!("/proc/{pid}/task"))
        .map(|tasks| {
            tasks
                .flatten()
                .filter_map(|task| fs::read_to_string(task.path().join("children")).ok())
                .flat_map(|children| {
                    children
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A walk's engine whose asking process was killed ends by its own deadline: its time limit and
/// the grace an orphan has. This test runs itself again as that process, whose walk computes
/// until its limit ends it.
#[cfg(target_os = "linux")]
#[test]
fn a_walk_outlives_the_process_that_asked_only_until_its_deadline() {
    if env::var_os(ORPHANING_MARKER).is_some() {
        engine(SHORT).spin(Class::Walk, &never).unwrap_err();
        return;
    }
    let mut asking = Command::new(env::current_exe().unwrap())
        .args(["--exact", ORPHANING_TEST, "--nocapture"])
        .env(ORPHANING_MARKER, "1")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let walking = loop {
        if let Some(walking) = children_of(asking.id()).pop() {
            break walking;
        }
        assert!(asking.try_wait().unwrap().is_none(), "the walk ended first");
        thread::yield_now();
    };
    asking.kill().unwrap();
    let killed = Instant::now();
    asking.wait().unwrap();
    while !gone(&walking) {
        assert!(
            killed.elapsed() < SHORT.time + ORPHAN_GRACE + TIME_LIMIT_GRACE,
            "{:?}",
            killed.elapsed()
        );
        thread::sleep(GONE_POLL);
    }
}

/// A repository whose `main`, checked out, is a commit over a parent commit, and whose tag
/// [`TAG`] is a tag object, the parent and the tag each rebuilt by a delta over a base past
/// [`SMALL`]'s memory cap.
fn swollen() -> (TempDir, Checked) {
    let dir = tempfile::tempdir().unwrap();
    let repo = gix::init(dir.path()).unwrap();
    let git_dir = repo.git_dir().to_path_buf();
    let objects = git_dir.join(OBJECTS);
    let swell = |kind, object| write_pack_of(&objects, kind, HUGE_BASE, &[Link::Insert(object)]);
    let parent = swell(Kind::Commit, SWOLLEN_COMMIT);
    let tag = swell(Kind::Tag, SWOLLEN_TAG);
    let tree = repo.objects.write_buf(Kind::Tree, b"").unwrap();
    let commit = format!("tree {tree}\nparent {parent}\n{SIGNATURES}\n\nchild\n");
    let commit = repo
        .objects
        .write_buf(Kind::Commit, commit.as_bytes())
        .unwrap();
    fs::write(git_dir.join(HEAD), HEAD_ON_MAIN).unwrap();
    fs::write(git_dir.join(MAIN_REF), format!("{commit}\n")).unwrap();
    fs::write(git_dir.join(TAG_REF), format!("{tag}\n")).unwrap();
    let checked = Checked::worktree(&Repo::discover(dir.path()).unwrap()).unwrap();
    (dir, checked)
}

/// A walk that reaches a commit or peels a tag rebuilt past the memory cap ends its engine, never
/// the process that asked, which goes on to start the next.
#[test_case(|engine, checked, _| engine.graph(checked, &HistorySource::Auto, 0, GRAPH_PAGE_LIMIT, &never).map(drop) ; "a_graph")]
#[test_case(|engine, checked, _| engine.graph(checked, &HistorySource::all(), 0, GRAPH_PAGE_LIMIT, &never).map(drop) ; "a_graph_of_every_ref")]
#[test_case(|engine, _, dir| engine.mention_log(dir, GRAPH_PAGE_LIMIT, &never).map(drop) ; "a_commit_mentions_log")]
#[test_case(|engine, checked, _| engine.diverged(checked, TAG_REF, DIVERGENCE_CAP, SMALL.time, &never).map(drop) ; "a_divergence_from_a_tag")]
fn a_walk_reaching_an_object_rebuilt_past_the_memory_cap_is_refused(
    read: fn(&Engine, &Checked, &Path) -> Result<(), ScmError>,
) {
    let (dir, checked) = swollen();
    let engine = engine(SMALL);
    #[cfg(target_os = "linux")]
    let peak = peak_memory();
    let refused = read(&engine, &checked, dir.path());
    assert!(
        matches!(refused, Err(ScmError::MemoryLimit(SMALL_MEBIBYTES))),
        "{refused:?}"
    );
    #[cfg(target_os = "linux")]
    assert!(peak_memory() < peak + PARENT_GROWTH);
    engine.noop().unwrap();
}

/// A [`Runner`] for operations refused before they run git.
#[cfg(target_os = "linux")]
struct Refused;

#[cfg(target_os = "linux")]
impl Runner for Refused {
    fn run(&self, command: Command, _: Duration) -> Result<Ran, String> {
        panic!("a refused operation ran {command:?}");
    }
}

/// A repository whose only ref is a tag that takes the engine a while to rebuild.
#[cfg(target_os = "linux")]
fn slow_tag() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = gix::init(dir.path()).unwrap();
    let objects = repo.git_dir().join(OBJECTS);
    let tag = write_pack_of(&objects, Kind::Tag, SMALL_BASE, &slow_chain(SWOLLEN_TAG));
    fs::write(repo.git_dir().join(TAG_REF), format!("{tag}\n")).unwrap();
    dir
}

/// An operation that checks the refs of a name before it runs git reads them in its engine, so a
/// tag of that name that takes past the time limit to peel refuses it within a second of that
/// limit.
#[cfg(target_os = "linux")]
#[test_case(|repo| ops::switch(repo, &Refused, SwitchRequest { branch: TAG.to_owned(), refuse_dirty: None, fast_forward: false }) ; "a_switch")]
#[test_case(|repo| ops::branch(repo, &Refused, BranchRequest { name: TAG.to_owned(), from: None }) ; "a_new_branch")]
#[test_case(|repo| ops::delete_branch(repo, &Refused, DeleteBranchRequest { name: TAG.to_owned(), force: true }) ; "a_branch_deletion")]
#[test_case(|repo| ops::delete_remote_branch(repo, &Refused, DeleteRemoteBranchRequest { name: TAG.to_owned() }) ; "a_remote_branch_deletion")]
#[test_case(|repo| ops::delete_tag(repo, &Refused, DeleteTagRequest { name: TAG.to_owned() }) ; "a_tag_deletion")]
#[test_case(|repo| ops::tag(repo, &Refused, TagRequest { name: TAG.to_owned(), id: ABSENT_COMMIT.to_owned(), message: None }) ; "a_new_tag")]
fn an_operation_whose_refs_peel_past_the_time_limit_is_refused_within_a_second_of_it(
    operation: fn(&Repo) -> Result<GitOutput, OpsError>,
) {
    let dir = slow_tag();
    start_from(PathBuf::from(BINARY), BRIEF);
    let repo = Repo::discover(dir.path()).unwrap();
    let started = Instant::now();
    let refused = operation(&repo);
    assert!(
        matches!(
            refused,
            Err(OpsError::Scm(ScmError::TimeLimit(seconds))) if seconds == BRIEF.time.as_secs()
        ),
        "{refused:?}"
    );
    assert!(
        started.elapsed() < BRIEF.time + TIME_LIMIT_GRACE,
        "{:?}",
        started.elapsed()
    );
}

/// An operation peels only the refs of the names it checks, so a tag of another name that takes
/// past the time limit to peel never holds it up.
#[cfg(target_os = "linux")]
#[test]
fn an_operation_peels_only_the_refs_it_names() {
    let dir = slow_tag();
    start_from(PathBuf::from(BINARY), SHORT);
    let repo = Repo::discover(dir.path()).unwrap();
    let request = DeleteTagRequest {
        name: TOPIC.to_owned(),
    };
    let refused = ops::delete_tag(&repo, &Refused, request);
    assert!(
        matches!(&refused, Err(OpsError::NoSuchTag(name)) if name == TOPIC),
        "{refused:?}"
    );
}

/// A worktree whose `HEAD` commit and whose index's blob of [`TEXT`] each rebuild through a
/// delta of `chain` ending in what they hold, over a base of `base_size` bytes. The index holds
/// [`TEXT`] at each of `stages`, and the worktree holds it as [`WORKTREE_TEXT`].
struct Written {
    dir: TempDir,
    blob: ObjectId,
}

impl Written {
    fn new(
        limits: Limits,
        base_size: u64,
        chain: fn(&'static [u8]) -> Vec<Link>,
        stages: &[Stage],
    ) -> Self {
        start_from(PathBuf::from(BINARY), limits);
        let dir = tempfile::tempdir().unwrap();
        let repo = gix::init(dir.path()).unwrap();
        let objects = repo.git_dir().join(OBJECTS);
        let blob = write_pack_of(&objects, Kind::Blob, base_size, &chain(TIP));
        let commit = write_pack_of(&objects, Kind::Commit, base_size, &chain(SWOLLEN_COMMIT));
        fs::write(repo.git_dir().join(HEAD), format!("{commit}\n")).unwrap();
        let state = gix::index::State::new(repo.object_hash());
        let mut index = gix::index::File::from_state(state, repo.index_path());
        for stage in stages {
            index.dangerously_push_entry(
                Default::default(),
                blob,
                Flags::from_stage(*stage),
                Mode::FILE,
                TEXT.into(),
            );
        }
        index
            .write(Default::default(), SharedPermissions::Umask)
            .unwrap();
        fs::write(dir.path().join(TEXT), WORKTREE_TEXT).unwrap();
        Self { dir, blob }
    }

    /// The index's and the worktree's bytes, and whether `index.lock` is there.
    fn written(&self) -> (Vec<u8>, Vec<u8>, bool) {
        let git_dir = self.dir.path().join(DOT_GIT);
        (
            fs::read(git_dir.join(INDEX)).unwrap(),
            fs::read(self.dir.path().join(TEXT)).unwrap(),
            git_dir.join(INDEX_LOCK).exists(),
        )
    }

    /// Runs `write` on [`TEXT`], as the workbench runs it, and what refused it.
    fn refusal(&self, write: GitWrite) -> String {
        let repo = Repo::discover(self.dir.path()).unwrap();
        let root = Root::new(self.dir.path()).unwrap();
        let refused = match write {
            GitWrite::Discard => repo
                .seen(&[TEXT])
                .and_then(|seen| repo.discard(&seen))
                .map_err(|error| error.to_string()),
            GitWrite::Unstage => repo.unstage(TEXT).map_err(|error| error.to_string()),
            GitWrite::StageHunk => {
                let edit = HunkEdit {
                    path: TEXT.to_owned(),
                    from: None,
                    action: HunkAction::Stage,
                    before: LineRange { start: 1, len: 1 },
                    after: LineRange { start: 1, len: 1 },
                    old_hash: String::new(),
                    new_hash: String::new(),
                };
                repo.apply_hunk(&root, &edit)
                    .map_err(|error| error.to_string())
            }
            GitWrite::Resolve => {
                let id = Some(self.blob.to_string());
                let expected = Expected {
                    stage_ids: ConflictStages {
                        base: None,
                        current: id.clone(),
                        incoming: id,
                    },
                    result_hash: repo
                        .working_result(&root, TEXT)
                        .unwrap()
                        .map(|file| file.hash),
                };
                let current = Resolution::Choice(Choice::Current);
                repo.resolve(&root, TEXT, &current, &expected, true)
                    .map_err(|error| error.to_string())
            }
        };
        refused.unwrap_err()
    }
}

/// A write the workbench makes from what git holds.
#[derive(Clone, Copy)]
enum GitWrite {
    Discard,
    Unstage,
    StageHunk,
    Resolve,
}

impl GitWrite {
    /// The index stages of [`TEXT`] the write starts from.
    fn stages(self) -> &'static [Stage] {
        match self {
            Self::Resolve => &[Stage::Ours, Stage::Theirs],
            _ => &[Stage::Unconflicted],
        }
    }
}

fn swelling(tip: &'static [u8]) -> Vec<Link> {
    vec![Link::Insert(tip)]
}

/// A write whose objects rebuild past the memory cap is refused with that cap in the engine that
/// reads them, never the process that writes, which leaves the index and the worktree as they
/// were and no lock behind.
#[test_case(GitWrite::Discard ; "a_discard")]
#[test_case(GitWrite::Unstage ; "an_unstage")]
#[test_case(GitWrite::StageHunk ; "a_hunk_staged")]
#[test_case(GitWrite::Resolve ; "a_resolution")]
fn a_write_from_objects_rebuilt_past_the_memory_cap_is_refused(write: GitWrite) {
    let written = Written::new(WRITE_LIMITS, HUGE_BASE, swelling, write.stages());
    let before = written.written();
    #[cfg(target_os = "linux")]
    let peak = peak_memory();
    assert_eq!(
        written.refusal(write),
        ScmError::MemoryLimit(SMALL_MEBIBYTES).to_string()
    );
    #[cfg(target_os = "linux")]
    assert!(peak_memory() < peak + PARENT_GROWTH);
    assert_eq!(written.written(), before);
    assert!(!before.2);
    Engine::current().noop().unwrap();
}

/// A write whose engine is ended at its time limit while it rebuilds the objects the write starts
/// from leaves the index and the worktree as they were and no lock behind.
#[cfg(target_os = "linux")]
#[test_case(GitWrite::Discard ; "a_discard")]
#[test_case(GitWrite::Unstage ; "an_unstage")]
#[test_case(GitWrite::StageHunk ; "a_hunk_staged")]
#[test_case(GitWrite::Resolve ; "a_resolution")]
fn a_write_whose_engine_ends_at_its_time_limit_writes_nothing(write: GitWrite) {
    let written = Written::new(BRIEF_WRITE_LIMITS, SMALL_BASE, slow_chain, write.stages());
    let before = written.written();
    assert_eq!(
        written.refusal(write),
        ScmError::TimeLimit(BRIEF_WRITE_LIMITS.time.as_secs()).to_string()
    );
    assert_eq!(written.written(), before);
    assert!(!before.2);
}

/// Commits `count` empty commits in the checkout `dir`, each with `message`.
fn commit_in(dir: &Path, count: usize, message: &str) {
    for _ in 0..count {
        git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    }
}

/// An origin of one commit, and a checkout of it laid out by `checkout`, which tracks
/// [`ORIGIN_MAIN`] from [`AHEAD`] commits past it, after the origin went [`BEHIND`] commits on.
fn tracking(root: &Path, checkout: fn(&Path, &Path) -> PathBuf) -> PathBuf {
    let origin = root.join(ORIGIN);
    fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "-q"]);
    commit_in(&origin, SHALLOW_DEPTH.parse().unwrap(), BASE_TEXT);
    let worktree = checkout(root, &origin);
    commit_in(&worktree, AHEAD, OURS_TEXT);
    commit_in(&origin, BEHIND, THEIRS_TEXT);
    git(&worktree, &["fetch", "-q"]);
    worktree
}

fn full_clone(root: &Path, origin: &Path) -> PathBuf {
    let url = format!("file://{}", origin.display());
    git(root, &["clone", "-q", &url, CLONE]);
    root.join(CLONE)
}

fn shallow_clone(root: &Path, origin: &Path) -> PathBuf {
    let url = format!("file://{}", origin.display());
    git(
        root,
        &["clone", "-q", "--depth", SHALLOW_DEPTH, &url, CLONE],
    );
    root.join(CLONE)
}

fn linked_tracking(root: &Path, origin: &Path) -> PathBuf {
    let clone = full_clone(root, origin);
    let linked = root.join(LINKED);
    let path = linked.to_str().unwrap();
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "--track",
            "-b",
            FEATURE,
            path,
            ORIGIN_MAIN,
        ],
    );
    linked
}

/// How far a checkout and its upstream moved apart reads the same in its engine as `git` counts
/// it, whether the checkout is a clone, a linked worktree or a shallow clone: as its upstream, as
/// its branch's state, and against the upstream's ref.
#[test_case(full_clone ; "a_clone")]
#[test_case(linked_tracking ; "a_linked_worktree")]
#[test_case(shallow_clone ; "a_shallow_clone")]
fn ahead_and_behind_read_in_the_engine_as_git_counts_them(checkout: fn(&Path, &Path) -> PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let worktree = tracking(root.path(), checkout);
    let counted = git(
        &worktree,
        &["rev-list", "--left-right", "--count", "HEAD...@{u}"],
    );
    let expected = format!("{AHEAD}\t{BEHIND}");
    assert_eq!(counted, expected);
    let branch = git(&worktree, &["branch", "--show-current"]);
    let checked = Checked::worktree(&Repo::discover(&worktree).unwrap()).unwrap();
    let engine = engine(WALK_LIMITS);

    let upstream = engine
        .upstream(&checked, &never)
        .unwrap()
        .expect("an upstream");
    let diverged = engine
        .diverged(
            &checked,
            ORIGIN_MAIN_REF,
            DIVERGENCE_CAP,
            WALK_LIMITS.time,
            &never,
        )
        .unwrap()
        .expect("the upstream's ref");
    let read = engine.branches(&checked, &never).unwrap();
    let state = read
        .states
        .branches
        .iter()
        .find(|state| state.name == branch)
        .and_then(|state| state.upstream.as_ref())
        .expect("the branch's upstream");

    for counts in [
        (upstream.ahead, upstream.behind),
        (diverged.ahead, diverged.behind),
        (state.ahead, state.behind),
    ] {
        assert_eq!(format!("{}\t{}", counts.0, counts.1), expected);
    }
}

/// Where a linked worktree's branches stand reads from what its engine compared for the main
/// checkout, since both share one repository: the commit both branches fork from is gone from
/// the objects by the time the worktree asks, which a walk would need.
#[test]
fn a_linked_worktree_reuses_the_comparisons_of_its_main_checkout() {
    let root = tempfile::tempdir().unwrap();
    let main = root.path().join(MAIN);
    fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q"]);
    commit_in(&main, 1, BASE_TEXT);
    let fork = git(&main, &["rev-parse", HEAD]);
    commit_in(&main, 1, THEIRS_TEXT);
    let linked = root.path().join(LINKED);
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            TOPIC,
            linked.to_str().unwrap(),
            &fork,
        ],
    );
    commit_in(&linked, AHEAD, OURS_TEXT);
    let engine = engine(WALK_LIMITS);
    let topic_base = |worktree: &Path| {
        let checked = Checked::worktree(&Repo::discover(worktree).unwrap()).unwrap();
        engine
            .branches(&checked, &never)
            .unwrap()
            .states
            .branches
            .into_iter()
            .find(|state| state.name == TOPIC)
            .and_then(|state| state.base)
    };
    let compared = topic_base(&main);
    assert_eq!(compared, Some(BaseState::Unmerged { ahead: AHEAD }));

    let (directory, file) = fork.split_at(2);
    fs::remove_file(main.join(DOT_GIT).join(OBJECTS).join(directory).join(file)).unwrap();

    assert_eq!(topic_base(&linked), compared);
}

/// The engine starts with none of the asking process's `GIT_*` variables but those naming the
/// global configuration. This test runs itself again as a child with those variables set, so
/// this process never writes its own environment.
#[test]
fn the_engine_keeps_only_the_global_git_configuration_of_the_environment() {
    if env::var_os(ENVIRONMENT_MARKER).is_none() {
        let status = Command::new(env::current_exe().unwrap())
            .args(["--exact", ENVIRONMENT_TEST, "--nocapture"])
            .env(ENVIRONMENT_MARKER, "1")
            .envs(GIT_VARIABLES)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        return;
    }
    let git: HashSet<String> = engine(INTERACTIVE_LIMITS)
        .environment()
        .unwrap()
        .into_iter()
        .filter(|name| name.starts_with(GIT_PREFIX))
        .collect();
    assert_eq!(git, KEPT_GIT_VARIABLES.map(str::to_owned).into());
}

/// A descriptor this process holds without close-on-exec, as one a library opened carelessly
/// is, never stays open in the engine.
#[cfg(target_os = "linux")]
#[test]
fn the_engine_holds_no_descriptor_but_its_standard_streams() {
    let inherited = File::open(BINARY).unwrap();
    // SAFETY: clears the close-on-exec flag of a descriptor `inherited` owns for the whole call.
    let cleared = unsafe { libc::fcntl(inherited.as_raw_fd(), libc::F_SETFD, 0) };
    assert_eq!(cleared, 0);
    assert_eq!(
        engine(INTERACTIVE_LIMITS).descriptors().unwrap(),
        STANDARD_STREAMS
    );
}
