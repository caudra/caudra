use std::collections::HashSet;
use std::convert::Infallible;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::id::SessionId;
use crate::{
    StateClass, StateDir, StorageError, atomic_write_volatile, exclusive_state_lock, lock_until,
    shared_state_lock, try_exclusive_existing_state_lock, try_exclusive_state_lock,
    try_shared_existing_state_lock, try_shared_state_lock,
};

use super::{SESSIONS_DB_LOCK_FILE, SessionError};

pub const INSTANCES_LOCK_FILE: &str = "caudra.instances.lock";
const SERVE_LOCK_FILE: &str = "caudra.serve.lock";
const NODE_LOCK_FILE: &str = "caudra.node.lock";
const ACTIVE_LEASE_PREFIX: &str = "caudra.db.active-";
const ACTIVE_LEASE_SUFFIX: &str = ".lock";
const ACTIVE_LEASE_CATALOG: &str = "caudra.db.active.lock";
const ACTIVE_LEASE_TURNSTILE: &str = "caudra.db.active.turnstile.lock";
const OWNER_FILE_MODE: u32 = 0o600;
const MAX_PID_BYTES: u64 = 16;
const OWNER_SUFFIX: &str = ".owner";
const LEASE_OWNER_VERSION: u32 = 1;
const MAX_OWNER_BYTES: u64 = 256;
const UNKNOWN_OWNER_VERSION: &str = "unsupported session lease owner version";
const READER_LOCK_WITHIN: Duration = Duration::from_secs(2);

type LeaseKey = (PathBuf, SessionId);
type TryLock = fn(&Path, u32) -> Result<Option<File>, StorageError>;

static PROCESS_LEASES: OnceLock<Mutex<HashSet<LeaseKey>>> = OnceLock::new();

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LeaseOwner {
    version: u32,
    pid: u32,
    private: bool,
}

pub struct SessionLease {
    id: SessionId,
    private: AtomicBool,
    privacy_write: Mutex<()>,
    process_key: LeaseKey,
    active_path: PathBuf,
    active_lock: Option<File>,
    _migration_lock: File,
    /// Dropped after [`Drop::drop`] lets the session go, which ends every
    /// [`Self::released`] wait.
    _releasing: flume::Sender<Infallible>,
    released: flume::Receiver<Infallible>,
}

impl SessionLease {
    pub fn acquire(state_dir: &StateDir, id: SessionId) -> Result<Self, SessionError> {
        Self::acquire_waiting(state_dir, id, None, false)
    }

    /// Restores same-process privacy before making the new lease observable.
    pub fn acquire_private(
        state_dir: &StateDir,
        id: SessionId,
        private: bool,
    ) -> Result<Self, SessionError> {
        Self::acquire_waiting(state_dir, id, None, private)
    }

    /// [`Self::acquire`], waiting at most `within` for the lock every lease
    /// takes: [`SessionError::LeaseLockBusy`] while another process still
    /// keeps it by then.
    pub fn acquire_within(
        state_dir: &StateDir,
        id: SessionId,
        within: Duration,
    ) -> Result<Self, SessionError> {
        Self::acquire_waiting(state_dir, id, Some(within), false)
    }

    fn acquire_waiting(
        state_dir: &StateDir,
        id: SessionId,
        within: Option<Duration>,
        private: bool,
    ) -> Result<Self, SessionError> {
        let migration_lock = shared_state_lock(
            &state_dir.path().join(SESSIONS_DB_LOCK_FILE),
            OWNER_FILE_MODE,
        )?;

        let state_path = fs::canonicalize(state_dir.path()).map_err(StorageError::from)?;
        let process_key = (state_path, id);
        let _catalog_lock = match within {
            None => write_catalog(state_dir.path())?,
            Some(within) => catalog_within(state_dir.path(), within, try_exclusive_state_lock)?,
        };
        cleanup_inactive_leases(state_dir, &process_key.0)?;
        {
            let mut leases = process_leases();
            if !leases.insert(process_key.clone()) {
                return Err(SessionError::SessionInUse { id });
            }
        }

        let lock_path = state_dir.path().join(active_lease_name(id));
        let active_lock = match try_exclusive_state_lock(&lock_path, OWNER_FILE_MODE) {
            Ok(Some(file)) => file,
            Ok(None) => {
                process_leases().remove(&process_key);
                return Err(SessionError::SessionInUse { id });
            }
            Err(error) => {
                process_leases().remove(&process_key);
                return Err(error.into());
            }
        };
        if let Err(error) = write_lease_owner(&lock_path, private) {
            process_leases().remove(&process_key);
            return Err(error.into());
        }

        let (releasing, released) = flume::bounded(0);
        Ok(Self {
            id,
            private: AtomicBool::new(private),
            privacy_write: Mutex::default(),
            process_key,
            active_path: lock_path,
            active_lock: Some(active_lock),
            _migration_lock: migration_lock,
            _releasing: releasing,
            released,
        })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Disconnects once the last share of this lease is gone and the session
    /// may be leased again, by this process or another.
    pub fn released(&self) -> flume::Receiver<Infallible> {
        self.released.clone()
    }

    pub fn is_private(&self) -> bool {
        self.private.load(Ordering::Acquire)
    }

    /// Changes only this live lease's browser visibility. The record is this
    /// lease's alone and replaced atomically, so no catalog lock is taken:
    /// a reader sees it either before or after the change.
    pub fn set_private(&self, private: bool) -> Result<(), SessionError> {
        let _writing = self
            .privacy_write
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        write_lease_owner(&self.active_path, private)?;
        self.private.store(private, Ordering::Release);
        Ok(())
    }

    pub fn validate(&self, state_dir: &StateDir, id: SessionId) -> Result<(), SessionError> {
        if self.id != id {
            return Err(SessionError::IdMismatch {
                log_id: self.id,
                given_id: id,
            });
        }
        let requested = fs::canonicalize(state_dir.path()).map_err(StorageError::from)?;
        if requested == self.process_key.0 {
            return Ok(());
        }
        Err(StorageError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "session lease for {id} belongs to {}, not {}",
                self.process_key.0.display(),
                requested.display()
            ),
        ))
        .into())
    }
}

impl std::fmt::Debug for SessionLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionLease")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        if let Some(parent) = self.active_path.parent()
            && let Ok(_catalog_lock) = write_catalog(parent)
            && let Some(file) = self.active_lock.take()
        {
            let _ = fs::remove_file(owner_path(&self.active_path));
            let _ = file.unlock();
            drop(file);
            let _ = fs::remove_file(&self.active_path);
        }
        process_leases().remove(&self.process_key);
    }
}

/// Proof that no other Caudra runs on this state directory: the exclusive
/// hold on the lock every [`SessionLease`] shares, which older builds take
/// too, and on the one every [`InstanceHold`] shares, which an ephemeral run
/// takes although its sessions lock a volatile database. Both wait until it
/// is dropped.
#[derive(Debug)]
pub struct InstanceLock {
    _sessions: File,
    _instances: File,
}

/// A running Caudra frontend's share of [`INSTANCES_LOCK_FILE`], held for the
/// life of the process so [`try_instance_lock`] sees it even while it has no
/// session open on the persistent database.
#[derive(Debug)]
pub struct InstanceHold {
    _file: File,
}

/// Takes the [`InstanceLock`] in the persistent root of `state_dir` if no
/// other Caudra runs, and returns `None` without waiting if one does.
pub fn try_instance_lock(state_dir: &StateDir) -> Result<Option<InstanceLock>, StorageError> {
    let root = state_dir.persistent_path();
    let Some(sessions) =
        try_exclusive_state_lock(&root.join(SESSIONS_DB_LOCK_FILE), OWNER_FILE_MODE)?
    else {
        return Ok(None);
    };
    Ok(
        try_exclusive_state_lock(&root.join(INSTANCES_LOCK_FILE), OWNER_FILE_MODE)?.map(
            |instances| InstanceLock {
                _sessions: sessions,
                _instances: instances,
            },
        ),
    )
}

/// Marks this process as a running Caudra until the hold is dropped, waiting
/// while an [`InstanceLock`] is held.
pub fn hold_instance(state_dir: &StateDir) -> Result<InstanceHold, StorageError> {
    Ok(InstanceHold {
        _file: shared_state_lock(
            &state_dir.persistent_path().join(INSTANCES_LOCK_FILE),
            OWNER_FILE_MODE,
        )?,
    })
}

/// Proof that this process is the one `caudra serve` of its state directory,
/// held for the life of the server. A record beside the lock file names the
/// holder, so a blocked migration can say which server to stop.
#[derive(Debug)]
pub struct ServeLock {
    _file: File,
}

/// Takes the [`ServeLock`] in the persistent root of `state_dir`, and returns
/// `None` without waiting while another server holds it.
pub fn try_serve_lock(state_dir: &StateDir) -> Result<Option<ServeLock>, StorageError> {
    Ok(
        try_owned_lock(&state_dir.persistent_path().join(SERVE_LOCK_FILE))?
            .map(|file| ServeLock { _file: file }),
    )
}

/// Proof that this process is the one `caudra node` of its state directory,
/// held for the life of the node. It is not the [`ServeLock`], so a server
/// and a node run on one state directory together.
#[derive(Debug)]
pub struct NodeLock {
    _file: File,
}

/// Takes the [`NodeLock`] in the persistent root of `state_dir`, and returns
/// `None` without waiting while another node holds it.
pub fn try_node_lock(state_dir: &StateDir) -> Result<Option<NodeLock>, StorageError> {
    Ok(try_owned_lock(&node_lock_path(state_dir))?.map(|file| NodeLock { _file: file }))
}

/// Whether a `caudra node` holds the [`NodeLock`] of `state_dir` now, probed
/// as [`serve_lock_held`] probes.
pub fn node_lock_held(state_dir: &StateDir) -> Result<bool, StorageError> {
    lock_held(&node_lock_path(state_dir))
}

/// The process ID the holder of the [`NodeLock`] of `state_dir` wrote, if any.
pub fn node_lock_pid(state_dir: &StateDir) -> Option<u32> {
    read_owner_pid(&node_lock_path(state_dir))
}

fn node_lock_path(state_dir: &StateDir) -> PathBuf {
    state_dir.persistent_path().join(NODE_LOCK_FILE)
}

/// Takes the lock at `path` and writes this process's ID beside it, never into it: on Windows
/// the lock bars every other handle from reading the file it covers.
fn try_owned_lock(path: &Path) -> Result<Option<File>, StorageError> {
    let Some(file) = try_exclusive_state_lock(path, OWNER_FILE_MODE)? else {
        return Ok(None);
    };
    let owner = format!("{}\n", process::id());
    if let Err(error) = atomic_write_volatile(&owner_path(path), owner.as_bytes(), OWNER_FILE_MODE)
    {
        tracing::warn!(
            path = %path.display(),
            %error,
            "could not record the process ID beside the lock"
        );
    }
    Ok(Some(file))
}

/// A running `caudra serve`, and its process when the lock file says so.
pub(crate) struct HeldServer {
    pub pid: Option<u32>,
}

/// The server holding the [`ServeLock`] of `state_dir`, if one runs. Best
/// effort, and it never creates the lock file.
pub(crate) fn held_server(state_dir: &StateDir) -> Option<HeldServer> {
    let path = state_dir.persistent_path().join(SERVE_LOCK_FILE);
    matches!(try_exclusive_existing_state_lock(&path), Ok(None)).then(|| HeldServer {
        pid: read_owner_pid(&path),
    })
}

/// Whether a `caudra serve` holds the [`ServeLock`] of `state_dir` now. The probe takes the
/// lock shared, so probes never contend with each other, and it never creates the lock file.
pub fn serve_lock_held(state_dir: &StateDir) -> Result<bool, StorageError> {
    lock_held(&state_dir.persistent_path().join(SERVE_LOCK_FILE))
}

fn lock_held(path: &Path) -> Result<bool, StorageError> {
    match try_shared_existing_state_lock(path) {
        Ok(probe) => Ok(probe.is_none()),
        Err(StorageError::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The sessions open right now on the persistent database, to name what
/// holds the [`InstanceLock`]. A bare reader or an ephemeral run holds it
/// without one, so this can be empty even when [`try_instance_lock`] returns
/// `None`.
pub fn open_instances(state_dir: &StateDir) -> Vec<SessionId> {
    session_holders(state_dir)
        .into_iter()
        .map(|held| held.id)
        .collect()
}

/// The sessions open right now on the persistent database, each with the
/// process that holds its lease when the lease file says so.
pub fn session_holders(state_dir: &StateDir) -> Vec<HeldSession> {
    held_sessions(&state_dir.for_class(StateClass::Persistent))
}

/// Who holds `id`'s lease on the persistent database right now, if anyone.
/// Only that lease is probed, under the lock every [`SessionLease::acquire`]
/// takes, so no acquire racing the probe fails because of it, and a lease
/// file is never created. The lock is waited for at most `within`:
/// [`SessionError::LeaseLockBusy`] while another process still keeps it
/// by then.
pub fn session_holder(
    state_dir: &StateDir,
    id: SessionId,
    within: Duration,
) -> Result<Option<HeldSession>, SessionError> {
    let root = state_dir.for_class(StateClass::Persistent);
    let _catalog = match catalog_within(root.path(), within, try_shared_state_lock) {
        Err(busy @ SessionError::LeaseLockBusy { .. }) => return Err(busy),
        locked => locked.ok(),
    };
    let path = root.path().join(active_lease_name(id));
    Ok(matches!(try_shared_existing_state_lock(&path), Ok(None)).then(|| held_lease(id, &path)))
}

fn held_lease(id: SessionId, path: &Path) -> HeldSession {
    HeldSession {
        id,
        pid: read_lease_owner(path).ok().flatten().map(|owner| owner.pid),
    }
}

/// The sessions hidden by a currently held lease. An unlocked crash record hides nothing.
/// Read once per request, before filtering, paging or counting session results.
pub fn private_sessions(state_dir: &StateDir) -> Result<HashSet<SessionId>, SessionError> {
    private_sessions_within(state_dir, READER_LOCK_WITHIN)
}

/// [`private_sessions`] with the caller's catalog-lock budget.
pub fn private_sessions_within(
    state_dir: &StateDir,
    within: Duration,
) -> Result<HashSet<SessionId>, SessionError> {
    let root = state_dir.for_class(StateClass::Persistent);
    if !root.path().exists() {
        return Ok(HashSet::new());
    }
    let _catalog = catalog_within(root.path(), within, try_shared_state_lock)?;
    let mut private = HashSet::new();
    for entry in fs::read_dir(root.path()).map_err(StorageError::from)? {
        let entry = entry.map_err(StorageError::from)?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(lease_session_id) else {
            continue;
        };
        let path = entry.path();
        if try_shared_existing_state_lock(&path)?.is_none()
            && read_lease_owner(&path)?.is_some_and(|owner| owner.private)
        {
            private.insert(id);
        }
    }
    Ok(private)
}

/// Takes the catalog lock to change which leases exist, waiting as long as it
/// takes. It only passes through the turnstile, so it never holds up a
/// bounded waiter that already stands there.
fn write_catalog(root: &Path) -> Result<File, StorageError> {
    drop(exclusive_state_lock(
        &root.join(ACTIVE_LEASE_TURNSTILE),
        OWNER_FILE_MODE,
    )?);
    exclusive_state_lock(&root.join(ACTIVE_LEASE_CATALOG), OWNER_FILE_MODE)
}

/// Takes the catalog lock with `try_lock`, waiting at most `within`.
///
/// `flock` keeps no queue, and a waiter that polls loses every hand-off to
/// one blocked in the kernel, so back-to-back holders could starve it. This
/// waiter holds the turnstile while it polls instead: every other taker
/// passes through the turnstile first, so once it stands there only those
/// already past it can take the catalog before it does.
fn catalog_within(root: &Path, within: Duration, try_lock: TryLock) -> Result<File, SessionError> {
    let busy = SessionError::LeaseLockBusy { within };
    let deadline = Instant::now() + within;
    let turnstile = root.join(ACTIVE_LEASE_TURNSTILE);
    let Some(_turnstile) = lock_until(deadline, || {
        try_exclusive_state_lock(&turnstile, OWNER_FILE_MODE)
    })?
    else {
        return Err(busy);
    };
    let catalog = root.join(ACTIVE_LEASE_CATALOG);
    lock_until(deadline, || try_lock(&catalog, OWNER_FILE_MODE))?.ok_or(busy)
}

/// Holds the lock every lease acquire and probe takes until dropped, as a
/// stalled process holding it would.
#[cfg(debug_assertions)]
pub fn hold_lease_catalog(state_dir: &StateDir) -> Result<File, StorageError> {
    exclusive_state_lock(
        &state_dir.path().join(ACTIVE_LEASE_CATALOG),
        OWNER_FILE_MODE,
    )
}

/// The sessions whose lease this process holds in the persistent root of
/// `state_dir`, from memory alone.
pub fn own_sessions(state_dir: &StateDir) -> Vec<SessionId> {
    let Ok(root) = fs::canonicalize(state_dir.for_class(StateClass::Persistent).path()) else {
        return Vec::new();
    };
    let mut own: Vec<SessionId> = process_leases()
        .iter()
        .filter(|(path, _)| *path == root)
        .map(|&(_, id)| id)
        .collect();
    own.sort_by_key(SessionId::to_string);
    own
}

/// The sessions whose lease this process holds in `state_dir`, keyed as
/// [`SessionLease::acquire`] keys them, from memory alone.
pub fn leased_here(state_dir: &StateDir) -> HashSet<SessionId> {
    let Ok(path) = fs::canonicalize(state_dir.path()) else {
        return HashSet::new();
    };
    process_leases()
        .iter()
        .filter(|(leased, _)| *leased == path)
        .map(|&(_, id)| id)
        .collect()
}

/// Whether this process holds `id`'s lease in `state_dir`, from memory alone.
pub fn is_leased_here(state_dir: &StateDir, id: SessionId) -> bool {
    fs::canonicalize(state_dir.path()).is_ok_and(|path| process_leases().contains(&(path, id)))
}

/// A session whose lease is held, and the process that holds it when its
/// lease file says so.
#[derive(Debug, PartialEq, Eq)]
pub struct HeldSession {
    pub id: SessionId,
    pub pid: Option<u32>,
}

/// A session whose lease a process holds, and the directory it runs in. Its
/// lease names the process only where the platform says, so this is how a
/// process tells its own sessions from those it finds held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSession {
    pub id: SessionId,
    /// `None` for a stored session being deleted that never opened here,
    /// which runs nowhere.
    pub cwd: Option<PathBuf>,
}

fn owner_path(lock_path: &Path) -> PathBuf {
    let mut path = lock_path.as_os_str().to_owned();
    path.push(OWNER_SUFFIX);
    PathBuf::from(path)
}

fn write_lease_owner(lock_path: &Path, private: bool) -> Result<(), StorageError> {
    let owner = LeaseOwner {
        version: LEASE_OWNER_VERSION,
        pid: process::id(),
        private,
    };
    atomic_write_volatile(
        &owner_path(lock_path),
        &serde_json::to_vec(&owner)?,
        OWNER_FILE_MODE,
    )
}

fn read_lease_owner(lock_path: &Path) -> Result<Option<LeaseOwner>, StorageError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let file = match options.open(owner_path(lock_path)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let owner: LeaseOwner = serde_json::from_reader(file.take(MAX_OWNER_BYTES))?;
    if owner.version != LEASE_OWNER_VERSION {
        return Err(StorageError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            UNKNOWN_OWNER_VERSION,
        )));
    }
    Ok(Some(owner))
}

/// The process ID the holder of the serve or node lock at `path` wrote beside it.
fn read_owner_pid(path: &Path) -> Option<u32> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let mut contents = String::new();
    options
        .open(owner_path(path))
        .ok()?
        .take(MAX_PID_BYTES)
        .read_to_string(&mut contents)
        .ok()?;
    contents.trim().parse().ok()
}

fn process_leases() -> std::sync::MutexGuard<'static, HashSet<LeaseKey>> {
    PROCESS_LEASES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Sessions whose lease is held right now, by this process or any other.
///
/// A lease file that still accepts a lock was left by a process that has
/// since gone, so it names nothing that is open. Leases are probed with shared
/// locks under the lock every [`SessionLease::acquire`] takes, so no acquire
/// racing the probe fails because of it. Best effort throughout: this only
/// ever explains a failure that already happened, and must not replace it
/// with one of its own.
pub(crate) fn held_sessions(state_dir: &StateDir) -> Vec<HeldSession> {
    probe_leases(state_dir, |_| {})
}

/// [`held_sessions`], calling `probed` with each lease it finds while that
/// lease's probe is still held.
fn probe_leases(state_dir: &StateDir, mut probed: impl FnMut(SessionId)) -> Vec<HeldSession> {
    if !state_dir.path().exists() {
        return Vec::new();
    }
    let Ok(_catalog) = catalog_within(state_dir.path(), READER_LOCK_WITHIN, try_shared_state_lock)
    else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(state_dir.path()) else {
        return Vec::new();
    };
    let mut held = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(lease_session_id) else {
            continue;
        };
        let path = entry.path();
        let probe = try_shared_existing_state_lock(&path);
        probed(id);
        if let Ok(None) = probe {
            held.push(held_lease(id, &path));
        }
    }
    held.sort_by_key(|session| session.id.to_string());
    held
}

/// Spelled in legacy base58 so an older build contends on the same lock file.
fn active_lease_name(id: SessionId) -> String {
    format!(
        "{ACTIVE_LEASE_PREFIX}{}{ACTIVE_LEASE_SUFFIX}",
        id.legacy_base58()
    )
}

fn lease_session_id(name: &str) -> Option<SessionId> {
    name.strip_prefix(ACTIVE_LEASE_PREFIX)
        .and_then(|name| name.strip_suffix(ACTIVE_LEASE_SUFFIX))
        .and_then(|raw| raw.parse().ok())
}

fn cleanup_inactive_leases(
    state_dir: &StateDir,
    canonical_state_path: &std::path::Path,
) -> Result<(), SessionError> {
    for entry in fs::read_dir(state_dir.path()).map_err(StorageError::from)? {
        let entry = entry.map_err(StorageError::from)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(raw_id) = name
            .strip_prefix(ACTIVE_LEASE_PREFIX)
            .and_then(|name| name.strip_suffix(ACTIVE_LEASE_SUFFIX))
        else {
            continue;
        };
        let Ok(id) = raw_id.parse::<SessionId>() else {
            continue;
        };
        if process_leases().contains(&(canonical_state_path.to_path_buf(), id)) {
            continue;
        }
        let path = entry.path();
        if let Some(file) = try_exclusive_state_lock(&path, OWNER_FILE_MODE)? {
            // The record goes while this holds the lease, so it is never one
            // a process that took the lease since has written.
            let _ = fs::remove_file(owner_path(&path));
            drop(file);
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(StorageError::from(error).into()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const OVERSIZED_PID: &str = "12345678901234567890";
    const CHILD_ENV: &str = "CAUDRA_SESSION_LEASE_TEST_CHILD";
    const CHILD_PATH_ENV: &str = "CAUDRA_SESSION_LEASE_TEST_PATH";
    const CHILD_ID_ENV: &str = "CAUDRA_SESSION_LEASE_TEST_ID";
    const CHILD_READY: &str = "session-lease-ready";
    const PROBE_WITHIN: Duration = Duration::from_millis(100);
    const PROBE_SLACK: Duration = Duration::from_millis(500);
    const WAITS_FOR_PROBE: &str = "an acquire racing a probe must wait for it, not fail as in use";

    #[test]
    fn single_and_listed_holders_read_the_atomic_owner_record() {
        const SIDECAR_PID: u32 = 4242;
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let lease = SessionLease::acquire(&state_dir, id).unwrap();
        let owner = LeaseOwner {
            version: LEASE_OWNER_VERSION,
            pid: SIDECAR_PID,
            private: false,
        };
        fs::write(
            owner_path(&lease.active_path),
            serde_json::to_vec(&owner).unwrap(),
        )
        .unwrap();
        let single = session_holder(&state_dir, id, PROBE_WITHIN);
        let listed = held_sessions(&state_dir);

        assert_eq!(
            single.unwrap(),
            Some(HeldSession {
                id,
                pid: Some(SIDECAR_PID)
            })
        );
        assert_eq!(
            listed,
            [HeldSession {
                id,
                pid: Some(SIDECAR_PID)
            }]
        );
    }

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, state_dir)
    }

    #[test]
    fn the_serve_lock_probe_sees_only_a_held_lock_and_leaves_no_file() {
        let (_temp, state_dir) = state_dir();
        let lock_file = state_dir.persistent_path().join(SERVE_LOCK_FILE);

        let before = serve_lock_held(&state_dir).unwrap();
        let created = lock_file.exists();
        let server = try_serve_lock(&state_dir).unwrap().unwrap();
        let while_held = serve_lock_held(&state_dir).unwrap();
        drop(server);
        let after = serve_lock_held(&state_dir).unwrap();

        assert_eq!(
            (before, created, while_held, after),
            (false, false, true, false)
        );
    }

    #[test]
    fn one_node_lock_names_its_holder_beside_the_serve_lock() {
        let (_temp, state_dir) = state_dir();
        let before = node_lock_held(&state_dir).unwrap();
        let _server = try_serve_lock(&state_dir).unwrap().unwrap();

        let node = try_node_lock(&state_dir).unwrap().unwrap();
        let second = try_node_lock(&state_dir).unwrap();
        let (while_held, holder) = (
            node_lock_held(&state_dir).unwrap(),
            node_lock_pid(&state_dir),
        );
        drop(node);
        let after = node_lock_held(&state_dir).unwrap();

        assert_eq!(
            (before, second.is_none(), while_held, holder, after),
            (false, true, true, Some(process::id()), false)
        );
    }

    #[test]
    fn second_lease_for_same_session_is_rejected() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let _lease = SessionLease::acquire(&state_dir, id).unwrap();

        assert!(matches!(
            SessionLease::acquire(&state_dir, id),
            Err(SessionError::SessionInUse { id: actual }) if actual == id
        ));
    }

    #[test]
    fn a_held_lease_is_found_and_a_free_one_never_created() {
        let (_temp, state_dir) = state_dir();
        let (held, free) = (SessionId::generate(), SessionId::generate());
        let _lease = SessionLease::acquire(&state_dir, held).unwrap();

        let holder = session_holder(&state_dir, held, PROBE_WITHIN)
            .unwrap()
            .unwrap();
        assert_eq!(holder.id, held);
        assert_eq!(holder.pid, Some(process::id()));
        assert_eq!(
            session_holder(&state_dir, free, PROBE_WITHIN).unwrap(),
            None
        );
        assert!(
            !state_dir
                .path()
                .join(format!("{ACTIVE_LEASE_PREFIX}{free}{ACTIVE_LEASE_SUFFIX}"))
                .exists()
        );
    }

    /// A process that keeps the lock every lease takes holds up a bounded
    /// probe or acquire no longer than its wait, which names why, and
    /// neither once it lets go.
    #[test]
    fn a_kept_lease_lock_holds_up_a_bounded_wait_only_that_long() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let catalog = hold_lease_catalog(&state_dir).unwrap();

        let started = Instant::now();
        let probed = session_holder(&state_dir, id, PROBE_WITHIN);
        let acquired = SessionLease::acquire_within(&state_dir, id, PROBE_WITHIN);
        let waited = started.elapsed();
        drop(catalog);

        assert!(
            matches!(probed, Err(SessionError::LeaseLockBusy { within }) if within == PROBE_WITHIN)
        );
        assert!(matches!(
            acquired,
            Err(SessionError::LeaseLockBusy { within }) if within == PROBE_WITHIN
        ));
        assert!(waited < PROBE_WITHIN * 2 + PROBE_SLACK, "{waited:?}");
        assert_eq!(session_holder(&state_dir, id, PROBE_WITHIN).unwrap(), None);
        assert!(SessionLease::acquire_within(&state_dir, id, PROBE_WITHIN).is_ok());
    }

    #[test]
    fn different_sessions_can_hold_leases() {
        let (_temp, state_dir) = state_dir();

        let first = SessionLease::acquire(&state_dir, SessionId::generate()).unwrap();
        let second = SessionLease::acquire(&state_dir, SessionId::generate()).unwrap();

        assert_ne!(first.id(), second.id());
    }

    #[test]
    fn lease_is_bound_to_its_state_directory() {
        let (_first_temp, first_state) = state_dir();
        let (_second_temp, second_state) = state_dir();
        let id = SessionId::generate();
        let lease = SessionLease::acquire(&first_state, id).unwrap();

        assert!(lease.validate(&second_state, id).is_err());
    }

    #[test]
    fn acquisition_removes_stale_crash_files() {
        let (_temp, state_dir) = state_dir();
        let stale_id = SessionId::generate();
        let stale_path = state_dir.path().join(format!(
            "{ACTIVE_LEASE_PREFIX}{stale_id}{ACTIVE_LEASE_SUFFIX}"
        ));
        fs::create_dir_all(state_dir.path()).unwrap();
        fs::write(&stale_path, []).unwrap();

        let _lease = SessionLease::acquire(&state_dir, SessionId::generate()).unwrap();

        assert!(!stale_path.exists());
    }

    /// R3-V8: another process's lease keeps the record naming it while
    /// this one acquires and cleans up.
    #[test]
    fn cleanup_keeps_the_owner_record_of_a_lease_held_elsewhere() {
        let (_temp, state_dir) = state_dir();
        let held_id = SessionId::generate();
        let held_path = state_dir.path().join(format!(
            "{ACTIVE_LEASE_PREFIX}{held_id}{ACTIVE_LEASE_SUFFIX}"
        ));
        fs::create_dir_all(state_dir.path()).unwrap();
        let _held = try_exclusive_state_lock(&held_path, OWNER_FILE_MODE)
            .unwrap()
            .unwrap();
        write_lease_owner(&held_path, false).unwrap();

        let _lease = SessionLease::acquire(&state_dir, SessionId::generate()).unwrap();

        assert_eq!(
            read_lease_owner(&held_path).unwrap().unwrap().pid,
            process::id()
        );
    }

    #[test]
    fn dropped_lease_can_be_reacquired() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let lock_path = state_dir.path().join(active_lease_name(id));
        drop(SessionLease::acquire(&state_dir, id).unwrap());

        assert!(!lock_path.exists());
        assert!(!owner_path(&lock_path).exists());
        assert_eq!(SessionLease::acquire(&state_dir, id).unwrap().id(), id);
    }

    /// The wait ends with the last share, never before, and the session is
    /// free to lease the moment it does.
    #[test]
    fn released_ends_with_the_last_share_and_frees_the_session() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let lease = Arc::new(SessionLease::acquire(&state_dir, id).unwrap());
        let other_share = Arc::clone(&lease);
        let released = lease.released();
        drop(lease);

        assert_eq!(released.try_recv(), Err(flume::TryRecvError::Empty));
        drop(other_share);

        assert_eq!(released.try_recv(), Err(flume::TryRecvError::Disconnected));
        assert_eq!(SessionLease::acquire(&state_dir, id).unwrap().id(), id);
    }

    #[test]
    fn instance_lock_is_refused_while_a_session_is_open() {
        let (_temp, state_dir) = state_dir();
        let lease = SessionLease::acquire(&state_dir, SessionId::generate()).unwrap();

        assert!(try_instance_lock(&state_dir).unwrap().is_none());

        drop(lease);
        assert!(try_instance_lock(&state_dir).unwrap().is_some());
    }

    #[test]
    fn instance_lock_is_refused_while_an_instance_is_held() {
        let (_temp, state_dir) = state_dir();
        let hold = hold_instance(&state_dir).unwrap();

        assert!(try_instance_lock(&state_dir).unwrap().is_none());
        assert!(
            try_exclusive_state_lock(
                &state_dir.path().join(SESSIONS_DB_LOCK_FILE),
                OWNER_FILE_MODE
            )
            .unwrap()
            .is_some(),
            "a refused instance lock must release the sessions lock"
        );

        drop(hold);
        assert!(try_instance_lock(&state_dir).unwrap().is_some());
    }

    #[test]
    fn an_ephemeral_run_holds_the_persistent_instance_lock() {
        let (_persistent_temp, persistent) = state_dir();
        let volatile = TempDir::new().unwrap();
        let ephemeral = StateDir::split(
            volatile.path().to_path_buf(),
            persistent.path().to_path_buf(),
        );
        let _hold = hold_instance(&ephemeral).unwrap();

        assert!(try_instance_lock(&persistent).unwrap().is_none());
    }

    #[test]
    fn open_instances_names_held_sessions() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let lease = SessionLease::acquire(&state_dir, id).unwrap();

        assert_eq!(open_instances(&state_dir), [id]);

        drop(lease);
        assert!(open_instances(&state_dir).is_empty());
    }

    #[test]
    fn a_held_lease_records_its_process_id() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let _lease = SessionLease::acquire(&state_dir, id).unwrap();
        let lock_path = state_dir.path().join(active_lease_name(id));

        let owner = read_lease_owner(&lock_path).unwrap().unwrap();
        assert_eq!(owner.version, LEASE_OWNER_VERSION);
        assert_eq!(owner.pid, process::id());
        assert!(!owner.private);
        assert_eq!(
            session_holder(&state_dir, id, PROBE_WITHIN).unwrap(),
            Some(HeldSession {
                id,
                pid: Some(process::id())
            })
        );
        assert_eq!(
            held_sessions(&state_dir),
            [HeldSession {
                id,
                pid: Some(process::id())
            }]
        );
    }

    #[test_case("123\n", Some(123) ; "recorded")]
    #[test_case("", None ; "empty")]
    #[test_case("abc", None ; "not_a_number")]
    #[test_case(OVERSIZED_PID, None ; "oversized")]
    fn owner_pid_is_read_from_the_record_beside_the_lock(contents: &str, expected: Option<u32>) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join(NODE_LOCK_FILE);
        fs::write(owner_path(&path), contents).unwrap();

        assert_eq!(read_owner_pid(&path), expected);
    }

    #[test]
    fn lease_holder_process() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        let state_dir =
            StateDir::from_path(PathBuf::from(std::env::var_os(CHILD_PATH_ENV).unwrap()));
        let id = std::env::var(CHILD_ID_ENV).unwrap().parse().unwrap();
        let lease = SessionLease::acquire(&state_dir, id).unwrap();
        lease.set_private(true).unwrap();
        println!("{CHILD_READY}");
        std::io::stdout().flush().unwrap();
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
    }

    #[test]
    fn killed_process_releases_lease() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sessions::lease::tests::lease_holder_process",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env(CHILD_PATH_ENV, state_dir.path())
            .env(CHILD_ID_ENV, id.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            while stdout.read_line(&mut line).unwrap() != 0 {
                if line.contains(CHILD_READY) {
                    let _ = ready_tx.send(true);
                    return;
                }
                line.clear();
            }
            let _ = ready_tx.send(false);
        });
        if ready_rx.recv_timeout(std::time::Duration::from_secs(5)) != Ok(true) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("lease holder did not become ready");
        }

        assert!(matches!(
            SessionLease::acquire(&state_dir, id),
            Err(SessionError::SessionInUse { id: actual }) if actual == id
        ));
        assert_eq!(
            held_sessions(&state_dir),
            [HeldSession {
                id,
                pid: Some(child.id())
            }]
        );

        assert_eq!(private_sessions(&state_dir).unwrap(), HashSet::from([id]));
        child.kill().unwrap();
        child.wait().unwrap();

        assert!(private_sessions(&state_dir).unwrap().is_empty());
        let stale = state_dir.path().join(active_lease_name(id));
        assert!(owner_path(&stale).exists());
        assert!(read_lease_owner(&stale).unwrap().unwrap().private);
        let _other = SessionLease::acquire(&state_dir, SessionId::generate()).unwrap();
        assert!(!owner_path(&stale).exists());
        assert_eq!(SessionLease::acquire(&state_dir, id).unwrap().id(), id);
    }

    /// An acquire that comes while a probe holds a lease file must wait for
    /// the probe, never refuse an unheld session as in use.
    #[test]
    fn an_acquire_racing_a_probe_waits_instead_of_finding_the_session_in_use() {
        let (_temp, state_dir) = state_dir();
        let id = SessionId::generate();
        let stale = state_dir.path().join(active_lease_name(id));
        drop(try_exclusive_state_lock(&stale, OWNER_FILE_MODE).unwrap());
        let mut raced = None;

        let held = probe_leases(&state_dir, |_| {
            raced = Some(SessionLease::acquire_within(&state_dir, id, Duration::ZERO));
        });

        assert!(held.is_empty());
        assert!(
            matches!(raced, Some(Err(SessionError::LeaseLockBusy { .. }))),
            "{WAITS_FOR_PROBE}: {raced:?}"
        );
        assert_eq!(SessionLease::acquire(&state_dir, id).unwrap().id(), id);
    }

    #[test]
    fn privacy_tracks_only_the_live_lease_and_public_restores_visibility() {
        let (_temp, storage) = state_dir();
        let id = SessionId::generate();
        let lease = SessionLease::acquire(&storage, id).unwrap();
        assert!(private_sessions(&storage).unwrap().is_empty());
        lease.set_private(true).unwrap();
        assert_eq!(private_sessions(&storage).unwrap(), HashSet::from([id]));
        assert!(lease.is_private());
        lease.set_private(false).unwrap();
        assert!(private_sessions(&storage).unwrap().is_empty());
        assert!(!lease.is_private());
        lease.set_private(true).unwrap();
        drop(lease);
        assert!(private_sessions(&storage).unwrap().is_empty());
    }

    #[test]
    fn failed_privacy_write_is_returned_to_the_caller() {
        let (_temp, storage) = state_dir();
        let id = SessionId::generate();
        let lease = SessionLease::acquire(&storage, id).unwrap();
        let sidecar = owner_path(&lease.active_path);
        fs::remove_file(&sidecar).unwrap();
        fs::create_dir(&sidecar).unwrap();
        assert!(lease.set_private(true).is_err());
        assert!(!lease.is_private());
        fs::remove_dir(&sidecar).unwrap();
        lease.set_private(false).unwrap();
        assert!(private_sessions(&storage).unwrap().is_empty());
    }

    #[test]
    fn privacy_changes_while_the_catalog_is_held() {
        let (_temp, storage) = state_dir();
        let lease = SessionLease::acquire(&storage, SessionId::generate()).unwrap();
        let catalog = hold_lease_catalog(&storage).unwrap();

        lease.set_private(true).unwrap();
        drop(catalog);

        assert!(lease.is_private());
        assert_eq!(
            private_sessions(&storage).unwrap(),
            HashSet::from([lease.id()])
        );
    }

    /// Threads that open and close leases back to back keep the catalog
    /// taken nearly all the time, with a holder always queued in the kernel
    /// for the next hand-off. A bounded waiter still takes it within the
    /// budget the TUI and browsers use, because the churn queues behind it.
    #[test_case(|state| private_sessions_within(state, READER_LOCK_WITHIN).map(drop) ; "privacy_snapshot")]
    #[test_case(|state| SessionLease::acquire_within(state, SessionId::generate(), READER_LOCK_WITHIN).map(drop) ; "lease_acquire")]
    fn a_bounded_waiter_is_not_starved_by_back_to_back_holders(
        wait: fn(&StateDir) -> Result<(), SessionError>,
    ) {
        const HOLDERS: usize = 8;
        const CYCLES_BEFORE_WAITING: usize = 16;
        let (_temp, storage) = state_dir();
        let stop = AtomicBool::new(false);
        let cycles = AtomicUsize::new(0);

        let waited = std::thread::scope(|scope| {
            for _ in 0..HOLDERS {
                scope.spawn(|| {
                    while !stop.load(Ordering::Acquire) {
                        drop(SessionLease::acquire(&storage, SessionId::generate()).unwrap());
                        cycles.fetch_add(1, Ordering::Release);
                    }
                });
            }
            while cycles.load(Ordering::Acquire) < CYCLES_BEFORE_WAITING {
                std::thread::yield_now();
            }
            let waited = wait(&storage);
            stop.store(true, Ordering::Release);
            waited
        });

        assert!(waited.is_ok(), "{waited:?}");
    }

    #[test]
    fn private_snapshot_obeys_the_callers_catalog_budget() {
        let (_temp, storage) = state_dir();
        let lease = SessionLease::acquire_private(&storage, SessionId::generate(), true).unwrap();
        let catalog = hold_lease_catalog(&storage).unwrap();
        assert!(matches!(
            private_sessions_within(&storage, Duration::ZERO),
            Err(SessionError::LeaseLockBusy { .. })
        ));
        drop(catalog);
        assert_eq!(
            private_sessions_within(&storage, Duration::ZERO).unwrap(),
            HashSet::from([lease.id()])
        );
    }
}
