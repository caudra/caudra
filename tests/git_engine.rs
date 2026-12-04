//! The git engine as the `caudra` binary runs it, the only place its limits hold: the engine's
//! own tests run it in their own process. The binary's engines read objects without gix's
//! allocation limit, as gix 0.92 does, so only the engine's own limits bound them.
#![cfg(debug_assertions)]

use std::collections::HashSet;
use std::env;
use std::fs;
#[cfg(target_os = "linux")]
use std::fs::File;
#[cfg(target_os = "linux")]
use std::iter;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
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
use caudra_files::fs::confined::{MAX_FILE_BYTES, MAX_GRAPH_BYTES};
use caudra_files::fs::tree::GitMark;
use caudra_files::scm::engine::{
    Checked, Class, ConflictRead, Engine, INTERACTIVE_LIMITS, Limits, MAX_ENGINES,
    MAX_MERGE_REGIONS, MERGE_LIMITS, MergePreview, REPOSITORY_CHANGED, SidesOf, WALK_LIMITS,
    start_from, statuses_begun, statuses_waiting,
};
use caudra_files::scm::repo::{ConflictLabels, HISTORY_PAGE_LIMIT, Ref, RefKind, Repo, ScmError};
use gix::ObjectId;
use gix::fs::SharedPermissions;
use gix::index::entry::{Flags, Mode};
use gix::object::Kind;
use gix::objs::Write as _;
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;
use workcell_git::MAX_DELTA_CHAIN;
#[cfg(unix)]
use workcell_git::OpenError;
use workcell_git::testing::{Link, write_pack};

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
/// How long past its time limit a job may take to be refused, its start included.
const TIME_LIMIT_GRACE: Duration = Duration::from_secs(1);
/// How long a stopped job may take to end its engine: far less than its time limit.
const PROMPTLY: Duration = Duration::from_secs(5);
/// Jobs started at once: twice the engines that may run.
const FLOOD: usize = 2 * MAX_ENGINES;
/// Requests for a status made at once.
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
const STANDARD_STREAMS: [&str; 3] = ["0", "1", "2"];
#[cfg(target_os = "linux")]
const PEAK_FIELD: &str = "VmHWM:";
#[cfg(target_os = "linux")]
const KIBIBYTE: u64 = 1024;
const GRAPH: &str = "people.cgraph";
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

/// A chain the engine takes a while to rebuild: [`LINK`] doubled to [`SWOLLEN_DOUBLINGS`] times
/// its size and back, over and over, up to [`MAX_DELTA_CHAIN`] links, ending in [`TIP`].
#[cfg(target_os = "linux")]
fn slow_chain() -> Vec<Link> {
    let swell =
        iter::once(Link::Insert(LINK)).chain(iter::repeat_n(Link::Double, SWOLLEN_DOUBLINGS));
    let mut chain: Vec<_> = swell.cycle().take(MAX_DELTA_CHAIN as usize - 1).collect();
    chain.push(Link::Insert(TIP));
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

/// The children of this process, those ended but not yet waited for included.
#[cfg(target_os = "linux")]
fn children() -> usize {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .map(|task| fs::read_to_string(task.unwrap().path().join("children")).unwrap_or_default())
        .map(|children| children.split_whitespace().count())
        .sum()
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
        repo.status().unwrap().len()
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
            repo.status().unwrap();
            repo.head_label();
            repo.web_remote().unwrap();
            repo.operation().unwrap();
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
    let drawn = Drawn::new(SMALL_BASE, &slow_chain());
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
