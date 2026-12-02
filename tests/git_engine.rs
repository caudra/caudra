//! The git engine as the `caudra` binary runs it, the only place its limits hold: the engine's
//! own tests run it in their own process. The binary's engines read objects without gix's
//! allocation limit, as gix 0.92 does, so only the engine's own limits bound them.
#![cfg(debug_assertions)]

use std::collections::HashSet;
use std::env;
#[cfg(target_os = "linux")]
use std::fs::{self, File};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use caudra_files::scm::engine::{
    Class, Engine, INTERACTIVE_LIMITS, Limits, MAX_ENGINES, MERGE_LIMITS,
};
use caudra_files::scm::repo::{Repo, ScmError};
use gix::ObjectId;
use tempfile::TempDir;
use test_case::test_case;
use workcell_git::MAX_DELTA_CHAIN;
use workcell_git::testing::{Link, write_pack};

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const MEBIBYTE: u64 = 1024 * 1024;
const TIP: &[u8] = b"tip";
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

fn engine(limits: Limits) -> Engine {
    Engine::Binary(PathBuf::from(BINARY), limits)
}

/// The binary's engine with its memory capped as macOS caps it, in mimalloc's arena with no data
/// limit, so that cap is proved where these tests run.
#[cfg(target_os = "linux")]
fn arena(limits: Limits) -> Engine {
    Engine::Arena(PathBuf::from(BINARY), limits)
}

/// A repository whose objects hold a pack of `chain` over a zero blob of `base_size` bytes, and
/// the id of the blob its last link rebuilds.
fn repository(base_size: u64, chain: &[Link]) -> (TempDir, Repo, ObjectId) {
    let dir = tempfile::tempdir().unwrap();
    let git_dir = gix::init(dir.path()).unwrap().git_dir().to_path_buf();
    let tip = write_pack(&git_dir.join("objects"), base_size, chain);
    let repo = Repo::discover(dir.path()).unwrap();
    (dir, repo, tip)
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
    let (_dir, repo, tip) = repository(SMALL_BASE, &[Link::Insert(TIP)]);
    assert_eq!(engine.blob(&repo, &tip.to_string(), &never).unwrap(), TIP);
}

/// A small blob stored as a delta over a base past the memory cap ends the engine that rebuilds
/// it, never the process that asked, which goes on to start the next.
#[test_case(engine(SMALL) ; "as_this_system_caps_it")]
#[cfg_attr(target_os = "linux", test_case(arena(SMALL) ; "as_macos_caps_it"))]
fn a_blob_rebuilt_past_the_memory_cap_is_refused(engine: Engine) {
    let (_dir, repo, tip) = repository(HUGE_BASE, &[Link::Insert(TIP)]);
    #[cfg(target_os = "linux")]
    let peak = peak_memory();
    let read = engine.blob(&repo, &tip.to_string(), &never);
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
    let (_dir, repo, tip) = repository(SMALL_BASE, &chain);
    assert!(matches!(
        engine(INTERACTIVE_LIMITS).blob(&repo, &tip.to_string(), &never),
        Err(ScmError::DeltaChainTooLong)
    ));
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
