//! Checkpoints the WAL off the commit path. SQLite's automatic checkpoint runs
//! inside the `COMMIT` that grows the WAL past its threshold, so whichever write
//! crossed it also waited while pages were copied into the database file and
//! synced. Write connections instead ask one thread per state dir, which
//! checkpoints on a connection of its own while the writer carries on.
//!
//! SQLite starts the WAL over, writing it in place rather than growing it, only
//! once a checkpoint has copied every frame before a write begins. Writes go on
//! while the thread checkpoints, so after it finishes, the next commit of this
//! process copies the few frames written meanwhile itself.

use std::collections::HashMap;
use std::ffi::c_int;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use flume::{Receiver, RecvTimeoutError, Sender, TrySendError};
use rusqlite::Connection;
use rusqlite::hooks::Wal;
use tracing::{debug, warn};

use super::{
    CheckpointResult, RuntimeRetry, SLOW_WRITE_THRESHOLD, SessionDatabase, SessionError, WalFrames,
};
use crate::{StateClass, StateDir};

/// WAL frames between checkpoint requests, 16 MiB of 4 KiB pages. Four times
/// SQLite's default, so the frequently rewritten pages are copied and the
/// database file synced once for every four checkpoints it would have run.
const CHECKPOINT_FRAMES: u64 = 4000;
/// How long a checkpointer with nothing asked of it keeps its thread.
const IDLE_EXIT: Duration = Duration::from_secs(60);
const THREAD_NAME: &str = "wal-checkpoint";
/// Checkpoints in a row that left the WAL as it was before one is reported.
const STALL_REPORT_AFTER: u32 = 2;

/// Checkpoints that kept leaving the WAL as it was: a reader held on to it,
/// or another connection held the checkpoint lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointStall {
    /// `None` when another connection held the checkpoint lock.
    pub frames: Option<WalFrames>,
}

#[derive(Default)]
struct Stalls {
    streak: u32,
    reported: bool,
    frames: Option<WalFrames>,
}

struct Handle {
    id: u64,
    sender: Sender<()>,
}

/// Where the WAL of one state dir stands for every write connection of this
/// process to it, in frames.
#[derive(Default)]
struct Progress {
    /// The WAL's length at the last checkpoint request. Asking once per
    /// [`CHECKPOINT_FRAMES`] new frames keeps the commits after a request from
    /// asking again while the WAL stays long.
    asked_at: AtomicU64,
    /// The WAL's length when the checkpointer last copied all of it, until a
    /// commit takes it to copy what came after. Zero when there is none.
    caught_up_to: AtomicU64,
}

/// Replaces SQLite's automatic checkpoint on `connection` with a request to
/// the checkpointer of `state_dir`. When no checkpointer can start, the commit
/// checkpoints as SQLite would have.
pub(super) fn watch(connection: &mut Connection, state_dir: &StateDir) -> Result<(), SessionError> {
    let dir = state_dir.for_class(StateClass::Persistent);
    let progress = progress(dir.path());
    connection.wal_hook(Some(move |wal: &mut Wal, frames: c_int| {
        let frames = u64::try_from(frames).unwrap_or_default();
        let mut asked_at = progress.asked_at.load(Ordering::Relaxed);
        if frames < asked_at {
            asked_at = 0;
            progress.asked_at.store(asked_at, Ordering::Relaxed);
        }
        if frames - asked_at >= CHECKPOINT_FRAMES {
            progress.asked_at.store(frames, Ordering::Relaxed);
            if !request(&dir) {
                wal.checkpoint()?;
            }
            return Ok(());
        }
        let caught_up_to = progress.caught_up_to.swap(0, Ordering::Relaxed);
        if caught_up_to > 0 && frames > caught_up_to {
            wal.checkpoint()?;
        }
        Ok(())
    }))?;
    Ok(())
}

fn progress(dir: &Path) -> Arc<Progress> {
    static PROGRESS: OnceLock<Mutex<HashMap<PathBuf, Arc<Progress>>>> = OnceLock::new();
    PROGRESS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(dir.to_path_buf())
        .or_default()
        .clone()
}

/// Leaves what was written after `result` to the next commit, when `result`
/// copied every frame there was.
fn caught_up(key: &Path, result: &CheckpointResult) {
    if let Some(frames) = result.frames
        && !result.busy
        && frames.logged > 0
        && frames.checkpointed == frames.logged
    {
        progress(key)
            .caught_up_to
            .store(frames.logged, Ordering::Relaxed);
    }
}

/// Asks the checkpointer of `dir` for a checkpoint, starting one if none is
/// running. A request made while one is queued joins it. Returns false when
/// no checkpointer could take it.
fn request(dir: &StateDir) -> bool {
    let mut checkpointers = checkpointers();
    if let Some(handle) = checkpointers.get(dir.path()) {
        match handle.sender.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => return true,
            Err(TrySendError::Disconnected(())) => {}
        }
    }
    let key = dir.path().to_path_buf();
    match spawn(dir.clone(), key.clone()) {
        Ok(handle) => {
            let _ = handle.sender.try_send(());
            checkpointers.insert(key, handle);
            true
        }
        Err(error) => {
            warn!(%error, path = %key.display(), "WAL checkpointer not started; the commit checkpoints");
            false
        }
    }
}

/// The stall of `dir`'s checkpoints, reported once for each run of
/// [`STALL_REPORT_AFTER`] or more checkpoints that left the WAL as it was.
pub fn take_checkpoint_stall(dir: &StateDir) -> Option<CheckpointStall> {
    let mut stalls = stalls();
    let stall = stalls.get_mut(dir.for_class(StateClass::Persistent).path())?;
    if stall.reported || stall.streak < STALL_REPORT_AFTER {
        return None;
    }
    stall.reported = true;
    Some(CheckpointStall {
        frames: stall.frames,
    })
}

fn record(key: &Path, result: &CheckpointResult) {
    let stalled = result.busy
        || result
            .frames
            .is_some_and(|frames| frames.logged > 0 && frames.checkpointed == 0);
    let mut stalls = stalls();
    if !stalled {
        stalls.remove(key);
        return;
    }
    let stall = stalls.entry(key.to_path_buf()).or_default();
    stall.streak = stall.streak.saturating_add(1);
    stall.frames = result.frames;
}

fn stalls() -> MutexGuard<'static, HashMap<PathBuf, Stalls>> {
    static STALLS: OnceLock<Mutex<HashMap<PathBuf, Stalls>>> = OnceLock::new();
    STALLS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn checkpointers() -> MutexGuard<'static, HashMap<PathBuf, Handle>> {
    static CHECKPOINTERS: OnceLock<Mutex<HashMap<PathBuf, Handle>>> = OnceLock::new();
    CHECKPOINTERS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn spawn(dir: StateDir, key: PathBuf) -> Result<Handle, io::Error> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = flume::bounded(1);
    thread::Builder::new()
        .name(THREAD_NAME.into())
        .spawn(move || run(&dir, &key, id, &receiver))?;
    Ok(Handle { id, sender })
}

fn run(dir: &StateDir, key: &Path, id: u64, receiver: &Receiver<()>) {
    loop {
        match receiver.recv_timeout(IDLE_EXIT) {
            Ok(()) => checkpoint(dir, key),
            Err(RecvTimeoutError::Timeout) => {
                if retire(key, id, receiver) {
                    return;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Lets an idle checkpointer go, unless a request reached it meanwhile.
/// Requests are sent with the registry locked, so none can arrive between the
/// check and the removal, and the next one starts a new checkpointer.
fn retire(key: &Path, id: u64, receiver: &Receiver<()>) -> bool {
    let mut checkpointers = checkpointers();
    if !receiver.is_empty() {
        return false;
    }
    if checkpointers.get(key).is_some_and(|handle| handle.id == id) {
        checkpointers.remove(key);
    }
    true
}

fn checkpoint(dir: &StateDir, key: &Path) {
    let started = Instant::now();
    let retry = RuntimeRetry::new(None, &|| false);
    let result =
        SessionDatabase::runtime(dir, &retry).and_then(|database| database.checkpoint(false));
    let elapsed_ms = started.elapsed().as_millis();
    match result {
        Ok(result) => {
            record(key, &result);
            caught_up(key, &result);
            let logged = result.frames.map(|frames| frames.logged);
            let checkpointed = result.frames.map(|frames| frames.checkpointed);
            if started.elapsed() >= SLOW_WRITE_THRESHOLD {
                warn!(
                    elapsed_ms,
                    busy = result.busy,
                    logged,
                    checkpointed,
                    "WAL checkpoint was slow"
                );
            } else {
                debug!(
                    elapsed_ms,
                    busy = result.busy,
                    logged,
                    checkpointed,
                    "WAL checkpointed"
                );
            }
        }
        Err(error) => warn!(%error, elapsed_ms, "WAL checkpoint failed"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::params;
    use tempfile::TempDir;

    use super::*;
    use crate::sessions::SESSIONS_DB_FILE;

    const FILLER_ROWS: usize = 40;
    const FILLER_HEX_BYTES: i64 = 512 * 1024;
    const PAGE_BYTES: u64 = 4096;
    const SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
    const SETTLE_POLL: Duration = Duration::from_millis(10);

    fn state_dir() -> (TempDir, StateDir) {
        let root = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(root.path().to_path_buf());
        (root, dir)
    }

    fn database_bytes(dir: &StateDir) -> u64 {
        fs::metadata(dir.path().join(SESSIONS_DB_FILE))
            .unwrap()
            .len()
    }

    /// Commits more than [`CHECKPOINT_FRAMES`] pages in one transaction.
    fn fill(database: &SessionDatabase) {
        let transaction = database.connection.unchecked_transaction().unwrap();
        for row in 0..FILLER_ROWS {
            transaction
                .execute(
                    "INSERT INTO state(scope, key, value, updated_at)
                     VALUES ('test', ?1, '\"' || hex(zeroblob(?2)) || '\"', 0)",
                    params![row.to_string(), FILLER_HEX_BYTES / 2],
                )
                .unwrap();
        }
        transaction.commit().unwrap();
    }

    fn write_small(database: &SessionDatabase, key: &str) {
        database
            .connection
            .execute(
                "INSERT INTO state(scope, key, value, updated_at) VALUES ('test', ?1, '0', 0)",
                [key],
            )
            .unwrap();
    }

    #[test]
    fn a_commit_past_the_threshold_asks_rather_than_checkpoints() {
        let (_root, dir) = state_dir();
        let database = SessionDatabase::open(&dir).unwrap();
        let before = database_bytes(&dir);
        let (sender, receiver) = flume::bounded(1);
        checkpointers().insert(
            dir.path().to_path_buf(),
            Handle {
                id: u64::MAX,
                sender,
            },
        );
        fill(&database);
        checkpointers().remove(dir.path());
        assert_eq!(receiver.try_recv(), Ok(()));
        assert_eq!(database_bytes(&dir), before);
    }

    #[test]
    fn commits_after_a_request_wait_for_as_many_new_frames() {
        let (_root, dir) = state_dir();
        let database = SessionDatabase::open(&dir).unwrap();
        let (sender, receiver) = flume::bounded(1);
        checkpointers().insert(
            dir.path().to_path_buf(),
            Handle {
                id: u64::MAX,
                sender,
            },
        );
        fill(&database);
        let first = receiver.try_recv();
        write_small(&database, "small");
        let after_small = receiver.try_recv();
        database
            .connection
            .execute(
                "DELETE FROM state WHERE scope = 'test' AND key != 'small'",
                [],
            )
            .unwrap();
        fill(&database);
        let after_fill = receiver.try_recv();
        checkpointers().remove(dir.path());

        assert_eq!(first, Ok(()));
        assert!(after_small.is_err());
        assert_eq!(after_fill, Ok(()));
    }

    #[test]
    fn the_commit_after_a_checkpoint_copies_what_came_meanwhile_so_the_wal_starts_over() {
        let (_root, dir) = state_dir();
        let database = SessionDatabase::open(&dir).unwrap();
        let checkpointer = SessionDatabase::open(&dir).unwrap();
        let (sender, _receiver) = flume::bounded(1);
        checkpointers().insert(
            dir.path().to_path_buf(),
            Handle {
                id: u64::MAX,
                sender,
            },
        );
        fill(&database);
        let reading = checkpointer.connection.unchecked_transaction().unwrap();
        reading
            .query_row("SELECT count(*) FROM state", [], |row| row.get::<_, i64>(0))
            .unwrap();
        let checkpointed = database.checkpoint(false).unwrap();
        write_small(&database, "meanwhile");
        drop(reading);
        caught_up(dir.path(), &checkpointed);

        write_small(&database, "copies");
        write_small(&database, "starts over");
        checkpointers().remove(dir.path());

        let logged = checkpointer
            .checkpoint(false)
            .unwrap()
            .frames
            .unwrap()
            .logged;
        assert!(
            logged < CHECKPOINT_FRAMES,
            "{logged} frames: the WAL kept growing"
        );
    }

    #[test]
    fn a_commit_past_the_threshold_is_checkpointed_into_the_database() {
        let (_root, dir) = state_dir();
        let database = SessionDatabase::open(&dir).unwrap();
        let before = database_bytes(&dir);
        fill(&database);
        let filled = before + CHECKPOINT_FRAMES * PAGE_BYTES;
        let deadline = Instant::now() + SETTLE_TIMEOUT;
        while database_bytes(&dir) < filled && Instant::now() < deadline {
            thread::sleep(SETTLE_POLL);
        }
        assert!(database_bytes(&dir) >= filled);
    }

    #[test]
    fn a_stall_is_reported_once_per_run() {
        let (_root, dir) = state_dir();
        let stalled = CheckpointResult {
            busy: false,
            frames: Some(WalFrames {
                logged: 1,
                checkpointed: 0,
            }),
        };
        let progressed = CheckpointResult {
            busy: false,
            frames: Some(WalFrames {
                logged: 1,
                checkpointed: 1,
            }),
        };

        record(dir.path(), &stalled);
        let early = take_checkpoint_stall(&dir);
        record(dir.path(), &stalled);
        let reported = take_checkpoint_stall(&dir);
        record(dir.path(), &stalled);
        let repeated = take_checkpoint_stall(&dir);
        record(dir.path(), &progressed);
        record(dir.path(), &stalled);
        record(dir.path(), &stalled);
        let again = take_checkpoint_stall(&dir);

        assert_eq!(early, None);
        assert_eq!(
            reported,
            Some(CheckpointStall {
                frames: stalled.frames
            })
        );
        assert_eq!(repeated, None);
        assert_eq!(
            again,
            Some(CheckpointStall {
                frames: stalled.frames
            })
        );
    }

    #[test]
    fn requests_share_one_checkpointer_per_state_dir() {
        let (_root, dir) = state_dir();
        SessionDatabase::open(&dir).unwrap();
        assert!(request(&dir));
        let first = checkpointers()[dir.path()].id;
        assert!(request(&dir));
        assert_eq!(checkpointers()[dir.path()].id, first);
    }
}
