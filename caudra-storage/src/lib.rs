//! Persistent storage. `atomic_write` writes to a `tempfile` in the same
//! directory then persists (atomic rename) for crash safety.
//! `atomic_write_permissions` sets file mode before persist (for auth keys at 0600).

pub mod active_endpoint;
pub mod agents;
pub mod anchored;
pub mod apps;
pub mod auth;
#[path = "sessions/automation.rs"]
mod automation;
#[path = "sessions/autopilot.rs"]
pub mod autopilot;
pub mod background;
pub mod backups;
pub mod board;
pub mod browser_profiles;
#[path = "sessions/cache_warming.rs"]
pub mod cache_warming;
pub mod chains;
pub mod changelog;
pub mod checkout;
pub mod columns;
#[path = "sessions/commission_spans.rs"]
pub mod commission_spans;
pub mod commit_origins;
pub mod computer_history;
pub mod computers;
pub mod decision_log;
pub mod decisions;
pub mod deferred;
pub mod efficiency;
pub mod embeddings;
pub mod endpoint_usage;
#[path = "sessions/engine_decisions.rs"]
pub mod engine_decisions;
pub mod fault;
#[path = "sessions/goal_log.rs"]
pub mod goal_log;
pub mod history_search;
#[path = "sessions/hooks.rs"]
pub mod hooks;
pub mod hub_managed;
pub mod id;
pub mod images;
pub mod init_lua_trust;
pub mod input_history;
pub mod integrations;
#[path = "sessions/learning.rs"]
pub mod learning;
pub mod local_documents;
pub mod log;
pub mod mail;
pub mod mail_events;
pub mod mail_ingress;
pub mod mail_journal;
pub mod mcp_trust;
pub mod media;
pub mod memory_collections;
pub mod memory_groups;
pub mod memory_index;
pub mod memory_journal;
pub mod memory_nudges;
pub mod memory_placement;
pub mod memory_sync;
pub mod messages;
pub mod model;
#[cfg(windows)]
mod nt;
pub mod origin_spool;
pub mod paths;
pub mod permission_config_trust;
pub mod permission_patterns;
pub mod permission_state;
pub mod plans;
pub mod prefs;
pub mod private_file;
pub mod project_identity;
pub mod project_registry;
pub mod projects;
pub mod prompt_stash;
#[path = "sessions/provider_account_switches.rs"]
pub mod provider_account_switches;
pub mod provider_accounts;
pub mod provider_rename;
pub mod remote_content;
pub mod retention;
mod scope;
#[path = "sessions/script_runs.rs"]
pub mod script_runs;
pub mod script_source;
#[path = "sessions/secrets.rs"]
pub mod secrets;
pub mod serve_record;
pub mod sessions;
pub mod shell_history;
pub mod shell_runs;
pub mod spaces;
pub mod speed_samples;
#[cfg(unix)]
mod stale_ephemeral;
pub mod state;
pub mod theme;
pub mod thinking;
#[path = "sessions/token_calibration.rs"]
pub mod token_calibration;
pub mod tool_calls;
pub mod tool_ledger;
pub mod tool_outputs;
pub mod topics;
pub mod turn_totals;
pub mod usage_ledger;
pub mod usage_merge;
pub mod usage_place;
pub mod version;
pub mod view;
pub(crate) mod words;
pub mod workbench;
pub mod workspace_binding;
pub mod worktree_origins;
pub mod worktrees;

pub use words::{
    DESCRIPTIVE_ID_ATTEMPTS, DESCRIPTIVE_ID_MAX_LEN, DescriptiveIdCandidates, derived_phrase,
    random_task_id,
};

pub use sessions::{
    INSTANCES_LOCK_FILE, InstanceHold, InstanceLock, NodeLock, ServeLock, hold_instance,
    node_lock_held, node_lock_pid, open_instances, serve_lock_held, try_instance_lock,
    try_node_lock, try_serve_lock,
};

#[cfg(unix)]
use rustix::process::getuid;
use serde::{Deserialize, Deserializer};
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::mem;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
#[cfg(not(unix))]
use std::process;
use std::sync::OnceLock;
#[cfg(windows)]
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;

use paths::state_dir;

#[cfg(windows)]
const RENAME_ATTEMPTS: usize = 20;
#[cfg(windows)]
const NUL_IN_PATH: &str = "path contains an embedded NUL";
const XDG_RUNTIME_DIR_ENV: &str = "XDG_RUNTIME_DIR";
const EPHEMERAL_DIR_PREFIX: &str = "caudra-ephemeral";
/// Where a skill's long reference is written out for the model to read.
pub const SKILL_REFERENCES_DIR: &str = "docs";
/// Held locked in an ephemeral root by the run that made it, for as long as
/// that run lives.
#[cfg(unix)]
const EPHEMERAL_LOCK_FILE: &str = "alive.lock";
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const STATE_DIRECTORY_MODE: u32 = 0o700;
const SESSION_ARTIFACT_LOCK_FILE: &str = "caudra.db.artifacts.lock";
/// How long a bounded state-lock wait sleeps between attempts. `flock`
/// grants no queue and no fairness, so a waiter polls rather than blocks.
const STATE_LOCK_POLL: Duration = Duration::from_millis(20);
const DIGIT_GROUP: usize = 3;

/// Where state lives. Normally one directory. An ephemeral run splits it:
/// session data goes to a volatile root removed at exit, while credentials,
/// preferences, and trust keep using the persistent root.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StateDir {
    root: PathBuf,
    persistent: Option<PathBuf>,
}

/// Which root a stored value belongs to during an ephemeral run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateClass {
    /// Preferences, trust, and credentials: written where a later run finds them.
    Persistent,
    /// Sessions and what they produce: discarded with an ephemeral run.
    Volatile,
}

/// Removes the volatile root when dropped. Held by the process that
/// activated ephemeral mode for as long as the run lasts, together with the
/// lock in the root that tells a later run this one still lives.
pub struct EphemeralRoot {
    path: PathBuf,
    #[cfg(unix)]
    _alive: File,
}

impl EphemeralRoot {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Leaves the root in place, still locked, for something that may write
    /// to it after this process lets go. The next ephemeral start removes it
    /// once this process is gone and the lock with it.
    pub fn leave_behind(self) {
        mem::forget(self);
    }
}

impl Drop for EphemeralRoot {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.path.display(), %error, "ephemeral state root not removed");
        }
    }
}

static PROCESS_OVERRIDE: OnceLock<StateDir> = OnceLock::new();

/// Where an ephemeral run keeps its volatile root: the runtime directory when
/// it names one, the temporary directory otherwise.
fn ephemeral_parent() -> PathBuf {
    env::var_os(XDG_RUNTIME_DIR_ENV)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .unwrap_or_else(env::temp_dir)
}

/// The volatile root the canonical `path` is in, of this process's ephemeral
/// run or of another one.
pub fn ephemeral_root_of(path: &Path) -> Option<PathBuf> {
    let parent = paths::incremental_canonicalize(&ephemeral_parent())?;
    let name = path.strip_prefix(&parent).ok()?.components().next()?;
    names_ephemeral_root(name.as_os_str()).then(|| parent.join(name))
}

/// The volatile roots below the canonical folder `path`, of every ephemeral run
/// on this machine.
pub fn ephemeral_roots_below(path: &Path) -> Vec<PathBuf> {
    paths::incremental_canonicalize(&ephemeral_parent())
        .filter(|parent| parent.starts_with(path))
        .and_then(|parent| fs::read_dir(parent).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| names_ephemeral_root(&entry.file_name()))
        .map(|entry| entry.path())
        .collect()
}

fn names_ephemeral_root(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| name.starts_with(EPHEMERAL_DIR_PREFIX))
}

pub struct SessionArtifactLock {
    _file: File,
}

impl StateDir {
    /// The process state directory. Returns the ephemeral split after
    /// [`Self::activate_ephemeral`] so every lazy resolver in the process
    /// agrees on where session data goes.
    pub fn resolve() -> Result<Self, StorageError> {
        if let Some(dir) = PROCESS_OVERRIDE.get() {
            return Ok(dir.clone());
        }
        Ok(Self::from_path(state_dir()?))
    }

    pub fn resolve_without_create() -> Result<Self, StorageError> {
        if let Some(dir) = PROCESS_OVERRIDE.get() {
            return Ok(dir.clone());
        }
        Ok(Self::from_path(paths::state_dir_path()?))
    }

    pub fn from_path(path: PathBuf) -> Self {
        Self {
            root: path,
            persistent: None,
        }
    }

    /// A split directory: `volatile` for sessions, `persistent` for the rest.
    pub fn split(volatile: PathBuf, persistent: PathBuf) -> Self {
        Self {
            root: volatile,
            persistent: Some(persistent),
        }
    }

    /// Creates a volatile root and makes every later [`Self::resolve`] in
    /// this process return the split. Fails when ephemeral mode was already
    /// activated.
    pub fn activate_ephemeral(persistent: Self) -> Result<(Self, EphemeralRoot), StorageError> {
        let (dir, root) = Self::ephemeral_beside(&persistent)?;
        if PROCESS_OVERRIDE.set(dir.clone()).is_err() {
            drop(root);
            return Err(StorageError::EphemeralAlreadyActive);
        }
        Ok((dir, root))
    }

    /// [`Self::ephemeral_in`] where an ephemeral run keeps its volatile root.
    pub fn ephemeral_beside(persistent: &Self) -> Result<(Self, EphemeralRoot), StorageError> {
        Self::ephemeral_in(persistent, &ephemeral_parent())
    }

    /// A volatile root in `parent` beside `persistent`, after removing the
    /// roots dead runs left there, without making this process ephemeral.
    /// `parent` is resolved first: the temp directory may sit below a link
    /// (`/var` on macOS), and the session database refuses to open through one.
    pub fn ephemeral_in(
        persistent: &Self,
        parent: &Path,
    ) -> Result<(Self, EphemeralRoot), StorageError> {
        #[cfg(unix)]
        let (volatile, alive) = {
            let parent = &fs::canonicalize(parent)?;
            stale_ephemeral::remove_stale_roots(parent, getuid().as_raw());
            stale_ephemeral::create_root(parent, File::try_lock, stale_ephemeral::random_suffix)?
        };
        #[cfg(not(unix))]
        let volatile = tempfile::Builder::new()
            .prefix(&format!("{EPHEMERAL_DIR_PREFIX}-{}-", process::id()))
            .tempdir_in(parent)?
            .keep();
        Ok((
            Self::split(volatile.clone(), persistent.persistent_path().to_path_buf()),
            EphemeralRoot {
                path: volatile,
                #[cfg(unix)]
                _alive: alive,
            },
        ))
    }

    /// The root for session data: the volatile root during an ephemeral run.
    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn persistent_path(&self) -> &Path {
        self.persistent.as_deref().unwrap_or(&self.root)
    }

    pub fn root_for(&self, class: StateClass) -> &Path {
        match class {
            StateClass::Persistent => self.persistent_path(),
            StateClass::Volatile => self.path(),
        }
    }

    /// The directory holding values of `class`, as its own `StateDir`.
    pub fn for_class(&self, class: StateClass) -> Self {
        Self::from_path(self.root_for(class).to_path_buf())
    }

    pub fn is_ephemeral(&self) -> bool {
        self.persistent.is_some()
    }

    pub fn ensure_subdir(&self, name: impl AsRef<Path>) -> Result<PathBuf, StorageError> {
        let dir = self.root.join(name);
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(STATE_DIRECTORY_MODE);
        builder.create(&dir)?;
        Ok(dir)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("home directory not found")]
    HomeNotSet,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("invalid provider authentication: {0}")]
    InvalidProviderAuth(String),
    #[error("invalid secret: {0}")]
    InvalidSecret(String),
    #[error("invalid integrations file: {0}")]
    InvalidIntegrations(String),
    #[error(transparent)]
    InvalidName(#[from] auth::NameError),
    #[error(transparent)]
    InvalidProviderAccountName(#[from] provider_accounts::ProviderAccountNameError),
    #[error(transparent)]
    InvalidProviderSlug(#[from] provider_accounts::ProviderSlugError),
    #[error("invalid provider account record: {0}")]
    InvalidProviderAccountRecord(String),
    #[error("invalid model endpoint rename record: {0}")]
    InvalidEndpointRename(String),
    #[error("provider account {0} already exists; choose another name or log it out first")]
    ProviderAccountExists(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("slug collision after max attempts")]
    SlugCollision,
    #[error("ephemeral state was already activated for this process")]
    EphemeralAlreadyActive,
    #[error("state database: {0}")]
    Database(Box<sessions::SessionError>),
    #[error("another Caudra process is changing the provider accounts. Try again")]
    ProviderAccountsBusy,
    #[error("another Caudra process is still renewing this MCP server's sign-in. Try again")]
    McpAuthBusy,
}

impl From<sessions::SessionError> for StorageError {
    fn from(error: sessions::SessionError) -> Self {
        match error {
            sessions::SessionError::Storage(error) => error,
            other => Self::Database(Box::new(other)),
        }
    }
}

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<(), StorageError> {
    let tmp = staged_write(path, data)?;
    tmp.as_file().sync_data()?;
    persist(tmp, path)
}

/// Atomic against readers, but not durable until the caller runs `sync_dir`
/// on the parent. Writing a batch costs two fsyncs per file through
/// `atomic_write`, which dominates everything else once the batch is large,
/// so a batch of immutable files should share one flush instead. A lone
/// write has nothing to amortise and wants `atomic_write`.
pub fn atomic_write_deferred(path: &Path, data: &[u8]) -> Result<(), StorageError> {
    let tmp = staged_write(path, data)?;
    rename_into_place(tmp, path)
}

/// Flushes directory entries left behind by `atomic_write_deferred`.
pub fn sync_dir(dir: &Path) {
    sync_dir_handle(dir);
}

fn staged_write(path: &Path, data: &[u8]) -> Result<NamedTempFile, StorageError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    if let Ok(metadata) = fs::metadata(path) {
        fs::set_permissions(tmp.path(), metadata.permissions())?;
    }
    Ok(tmp)
}

pub fn atomic_write_permissions(path: &Path, data: &[u8], mode: u32) -> Result<(), StorageError> {
    let tmp = temp_with_permissions(path, data, mode)?;
    tmp.as_file().sync_all()?;
    persist(tmp, path)
}

/// [`atomic_write_permissions`] without its fsyncs, for a record that only
/// means something while a live process holds a lock beside it: readers see
/// the old contents or the new, and a crash leaves a record nobody honours.
pub(crate) fn atomic_write_volatile(
    path: &Path,
    data: &[u8],
    mode: u32,
) -> Result<(), StorageError> {
    rename_into_place(temp_with_permissions(path, data, mode)?, path)
}

fn temp_with_permissions(
    path: &Path,
    data: &[u8],
    mode: u32,
) -> Result<NamedTempFile, StorageError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    #[cfg(unix)]
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(mode))?;
    #[cfg(not(unix))]
    let _ = mode;
    Ok(tmp)
}

pub(crate) fn exclusive_state_lock(path: &Path, mode: u32) -> Result<File, StorageError> {
    let file = open_state_lock(path, mode)?;
    file.lock()?;
    Ok(file)
}

pub fn try_exclusive_state_lock(path: &Path, mode: u32) -> Result<Option<File>, StorageError> {
    let file = open_state_lock(path, mode)?;
    try_lock(file, File::try_lock)
}

pub(crate) fn shared_state_lock(path: &Path, mode: u32) -> Result<File, StorageError> {
    let file = open_state_lock(path, mode)?;
    file.lock_shared()?;
    Ok(file)
}

pub(crate) fn try_shared_state_lock(path: &Path, mode: u32) -> Result<Option<File>, StorageError> {
    let file = open_state_lock(path, mode)?;
    try_lock(file, File::try_lock_shared)
}

/// [`try_exclusive_state_lock`] for a lock whose directory must already exist,
/// so taking it never brings back a directory another process moved away.
pub(crate) fn try_exclusive_lock_in_place(
    path: &Path,
    mode: u32,
) -> Result<Option<File>, StorageError> {
    try_lock(open_lock_file(path, mode)?, File::try_lock)
}

fn open_state_lock(path: &Path, mode: u32) -> Result<File, StorageError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    open_lock_file(path, mode)
}

fn open_lock_file(path: &Path, mode: u32) -> Result<File, StorageError> {
    validate_lock_path(path)?;
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    options
        .mode(mode)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    #[cfg(not(unix))]
    let _ = mode;
    let file = options.open(path)?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(file)
}

fn try_lock(
    file: File,
    lock: fn(&File) -> Result<(), fs::TryLockError>,
) -> Result<Option<File>, StorageError> {
    match lock(&file) {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Turns the shared lock `file` holds into an exclusive one. Windows locks
/// stack rather than convert, so there the shared lock is released first and
/// taken again when another holder keeps the exclusive lock out.
pub(crate) fn try_upgrade_lock(file: &File) -> Result<(), fs::TryLockError> {
    #[cfg(windows)]
    {
        unlock_once(file).map_err(fs::TryLockError::Error)?;
        file.try_lock().or_else(|error| {
            file.lock_shared().map_err(fs::TryLockError::Error)?;
            Err(error)
        })
    }
    #[cfg(not(windows))]
    file.try_lock()
}

/// Turns the exclusive lock `file` holds back into a shared one. On Windows
/// the shared lock stacks on the exclusive one, and one unlock then releases
/// the exclusive one first, so other readers never see the file unlocked.
pub(crate) fn downgrade_lock(file: &File) -> io::Result<()> {
    file.lock_shared()?;
    #[cfg(windows)]
    unlock_once(file)?;
    Ok(())
}

/// Releases one of the locks `file` holds, where `File::unlock` releases both
/// an exclusive and a shared one.
#[cfg(windows)]
fn unlock_once(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::UnlockFile;

    if unsafe { UnlockFile(file.as_raw_handle(), 0, 0, u32::MAX, u32::MAX) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) fn shared_existing_state_lock(path: &Path) -> Result<File, StorageError> {
    let file = existing_state_lock(path)?;
    file.lock_shared()?;
    Ok(file)
}

pub(crate) fn try_exclusive_existing_state_lock(path: &Path) -> Result<Option<File>, StorageError> {
    try_lock(existing_state_lock(path)?, File::try_lock)
}

pub(crate) fn try_shared_existing_state_lock(path: &Path) -> Result<Option<File>, StorageError> {
    try_lock(existing_state_lock(path)?, File::try_lock_shared)
}

fn existing_state_lock(path: &Path) -> Result<File, StorageError> {
    validate_lock_path(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    Ok(options.open(path)?)
}

fn validate_lock_path(path: &Path) -> Result<(), StorageError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let parent_metadata = fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(StorageError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("lock parent {} is not a real directory", parent.display()),
        )));
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(StorageError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("lock path {} is not a regular file", path.display()),
            )))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn lock_session_artifacts(state_dir: &StateDir) -> Result<SessionArtifactLock, StorageError> {
    let file = exclusive_state_lock(&state_dir.path().join(SESSION_ARTIFACT_LOCK_FILE), 0o600)?;
    Ok(SessionArtifactLock { _file: file })
}

/// Takes the artifact lock, giving up after `budget` instead of waiting for as
/// long as it takes.
///
/// This lock is one file for the whole state directory, so every concurrent
/// caudra contends for it whatever workspace it is in, and `flock` hands out no
/// queue: a waiter can be overtaken indefinitely by processes that keep
/// re-acquiring. Callers that must finish on a deadline take the bounded form
/// and do without the artifact rather than inherit an unbounded wait.
pub fn lock_session_artifacts_within(
    state_dir: &StateDir,
    budget: Duration,
) -> Result<Option<SessionArtifactLock>, StorageError> {
    let path = state_dir.path().join(SESSION_ARTIFACT_LOCK_FILE);
    Ok(exclusive_state_lock_within(&path, 0o600, budget)?
        .map(|file| SessionArtifactLock { _file: file }))
}

/// [`exclusive_state_lock`], giving up after `budget`: `None` while another
/// process still holds the lock by then.
pub(crate) fn exclusive_state_lock_within(
    path: &Path,
    mode: u32,
    budget: Duration,
) -> Result<Option<File>, StorageError> {
    lock_until(Instant::now() + budget, || {
        try_exclusive_state_lock(path, mode)
    })
}

/// Retries `attempt` until it takes its lock or `deadline` passes: `None`
/// while the lock is still held by then.
pub(crate) fn lock_until(
    deadline: Instant,
    mut attempt: impl FnMut() -> Result<Option<File>, StorageError>,
) -> Result<Option<File>, StorageError> {
    loop {
        if let Some(file) = attempt()? {
            return Ok(Some(file));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(STATE_LOCK_POLL.min(remaining));
    }
}

/// `into_parts` drops the auto-cleanup-on-drop guarantee, but we need the
/// File handle closed (Windows can't rename an open file) and tempfile's
/// `persist()` doesn't support the fibonacci backoff retry that Windows
/// virus scanners require. On failure, we manually clean up the temp file.
fn persist(tmp: NamedTempFile, path: &Path) -> Result<(), StorageError> {
    rename_into_place(tmp, path)?;
    sync_parent_dir(path);
    Ok(())
}

fn rename_into_place(tmp: NamedTempFile, path: &Path) -> Result<(), StorageError> {
    let (_, tmp_path) = tmp.into_parts();
    retry_rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        StorageError::Io(e)
    })
}

pub fn durable_rename(src: &Path, dest: &Path) -> io::Result<()> {
    retry_rename(src, dest)
}

#[cfg(windows)]
pub fn durable_rename_noreplace(src: &Path, dest: &Path) -> io::Result<()> {
    retry_rename_with(src, dest, false)
}

/// A rename is durable only once the directory entry reaches disk; without
/// this a freshly created file can vanish after power loss even though the
/// write returned Ok. Best effort: not every filesystem accepts a directory
/// fsync. Windows gets the same from `MOVEFILE_WRITE_THROUGH` in
/// `retry_rename`.
pub(crate) fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        sync_dir_handle(dir);
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub(crate) fn sync_parent_dir_durable(path: &Path) -> Result<(), StorageError> {
    sync_parent_dir_io(path).map_err(StorageError::from)
}

pub(crate) fn sync_parent_dir_io(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn sync_dir_handle(dir: &Path) {
    #[cfg(unix)]
    if let Ok(f) = fs::File::open(dir) {
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Rename with fibonacci backoff to handle transient `PermissionDenied` from
/// virus scanners on Windows. 20 steps from 1ms sums to ~18 seconds.
/// Matches the pattern used by juliaup and rustup.
///
/// On non-Windows platforms, `PermissionDenied` from rename is a real
/// permissions problem (different user, immutable flag, etc.) that
/// retrying will not fix, so we just call rename once.
#[cfg(windows)]
fn retry_rename(src: &Path, dest: &Path) -> std::io::Result<()> {
    retry_rename_with(src, dest, true)
}

#[cfg(windows)]
fn retry_rename_with(src: &Path, dest: &Path, replace: bool) -> std::io::Result<()> {
    let original_permissions = if replace {
        fs::metadata(dest)
            .ok()
            .map(|metadata| metadata.permissions())
            .filter(fs::Permissions::readonly)
    } else {
        None
    };
    if let Some(permissions) = &original_permissions {
        let mut writable = permissions.clone();
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows replacement requires clearing the read-only attribute, not changing Unix permissions"
        )]
        writable.set_readonly(false);
        fs::set_permissions(dest, writable)?;
    }
    let mut a: u64 = 0;
    let mut b: u64 = 1;
    let result = (|| {
        for _ in 0..RENAME_ATTEMPTS {
            match move_file_write_through(src, dest, replace) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    thread::sleep(Duration::from_millis(b));
                    let next = a.saturating_add(b);
                    a = b;
                    b = next;
                }
                Err(e) => return Err(e),
            }
        }
        move_file_write_through(src, dest, replace)
    })();
    if result.is_err()
        && let Some(permissions) = original_permissions
    {
        fs::set_permissions(dest, permissions)?;
    }
    result
}

#[cfg(windows)]
fn move_file_write_through(src: &Path, dest: &Path, replace: bool) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let src = windows_wide_path(src)?;
    let dest = windows_wide_path(dest)?;
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    if unsafe { MoveFileExW(src.as_ptr(), dest.as_ptr(), flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn windows_wide_path(path: &Path) -> io::Result<Vec<u16>> {
    if path.as_os_str().encode_wide().any(|unit| unit == 0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, NUL_IN_PATH));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = fs::canonicalize(parent)?;
    let path = match path.file_name() {
        Some(name) => parent.join(name),
        None => parent,
    };
    Ok(path.as_os_str().encode_wide().chain(Some(0)).collect())
}

#[cfg(not(windows))]
fn retry_rename(src: &Path, dest: &Path) -> std::io::Result<()> {
    fs::rename(src, dest)
}

pub fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A whole number in full, such as `1,830,000`.
pub fn format_integer(value: u64) -> String {
    let digits = value.to_string();
    let separators = digits.len().saturating_sub(1) / DIGIT_GROUP;
    let mut grouped = String::with_capacity(digits.len().saturating_add(separators));
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(DIGIT_GROUP) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// Reads a field that was sent, as `Some(None)` when it holds `null`. With
/// `#[serde(default)]` it is `None` when left out.
pub fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use test_case::test_case;

    const CWD: &str = "/repo";
    const INPUT_HISTORY_KEY: &str = "input.history";
    const ORIGINAL: &[u8] = b"original";
    const OWNER_ONLY_FILE_MODE: u32 = 0o600;
    const PERSISTENT_TRACE: &str = "ephemeral session data reached the persistent root";
    const TOOL_OUTPUT: &str = "tool output";
    const PROMPT_STASH_KEY: &str = "input.stash";
    const REPLACEMENT: &[u8] = b"replacement";
    #[cfg(windows)]
    const INVALID_RENAME_SOURCE: &str = "invalid\0source";
    #[cfg(windows)]
    const NUL_PATH_SUFFIX: &str = "\0ignored";
    #[cfg(unix)]
    const FILE_MODE_MASK: u32 = 0o777;
    #[cfg(unix)]
    const LINK_TARGET: &str = "private";
    #[cfg(unix)]
    const LINK_NAME: &str = "var";

    const LOCK_FREE_MSG: &str = "an uncontended artifact lock must be granted";
    const LOCK_BUSY_MSG: &str = "a held artifact lock must time out, not block forever";
    const LOCK_BUDGET_MSG: &str = "the wait must respect its budget";
    const LOCK_BUDGET: Duration = Duration::from_millis(120);

    /// The artifact lock is one file for every caudra on the machine, and
    /// `flock` offers no queue, so the bounded form is what keeps a deadline
    /// from becoming someone else's workload.
    #[test]
    fn a_held_artifact_lock_times_out_instead_of_blocking() {
        let root = tempfile::tempdir().unwrap();
        let state_dir = StateDir::from_path(root.path().to_path_buf());

        let held = lock_session_artifacts_within(&state_dir, LOCK_BUDGET)
            .unwrap()
            .expect(LOCK_FREE_MSG);

        let started = Instant::now();
        let contended = lock_session_artifacts_within(&state_dir, LOCK_BUDGET).unwrap();
        let waited = started.elapsed();
        assert!(contended.is_none(), "{LOCK_BUSY_MSG}");
        assert!(waited >= LOCK_BUDGET, "{LOCK_BUDGET_MSG}");

        drop(held);
        assert!(
            lock_session_artifacts_within(&state_dir, LOCK_BUDGET)
                .unwrap()
                .is_some(),
            "{LOCK_FREE_MSG}"
        );
    }

    #[derive(Clone, serde::Deserialize, serde::Serialize)]
    struct TestMessage;

    impl sessions::TitleSource for TestMessage {
        fn first_user_text(&self) -> Option<&str> {
            None
        }
    }

    fn tree_entries(root: &Path) -> Vec<PathBuf> {
        fn collect(root: &Path, dir: &Path, entries: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                entries.push(path.strip_prefix(root).unwrap().to_path_buf());
                if path.is_dir() {
                    collect(root, &path, entries);
                }
            }
        }

        let mut entries = Vec::new();
        collect(root, root, &mut entries);
        entries.sort();
        entries
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        fs::write(&path, ORIGINAL).unwrap();

        atomic_write(&path, REPLACEMENT).unwrap();

        assert_eq!(fs::read(path).unwrap(), REPLACEMENT);
    }

    #[cfg(windows)]
    #[test_case(true; "source")]
    #[test_case(false; "destination")]
    fn rename_rejects_nul_paths_without_using_the_truncated_path(invalid_source: bool) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        fs::write(&source, REPLACEMENT).unwrap();
        fs::write(&destination, ORIGINAL).unwrap();
        let mut invalid = if invalid_source {
            &source
        } else {
            &destination
        }
        .as_os_str()
        .to_os_string();
        invalid.push(NUL_PATH_SUFFIX);
        let (source_argument, destination_argument) = if invalid_source {
            (PathBuf::from(invalid), destination.clone())
        } else {
            (source.clone(), PathBuf::from(invalid))
        };

        let error =
            move_file_write_through(&source_argument, &destination_argument, true).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), NUL_IN_PATH);
        assert_eq!(fs::read(source).unwrap(), REPLACEMENT);
        assert_eq!(fs::read(destination).unwrap(), ORIGINAL);
    }

    #[cfg(windows)]
    #[test_case(false; "no_replace")]
    #[test_case(true; "replace")]
    fn failed_rename_preserves_readonly_destination(replace: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        fs::write(&path, ORIGINAL).unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();

        let error =
            retry_rename_with(&dir.path().join(INVALID_RENAME_SOURCE), &path, replace).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(fs::metadata(&path).unwrap().permissions().readonly());
        assert_eq!(fs::read(&path).unwrap(), ORIGINAL);
        fs::set_permissions(path, original_permissions).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn atomic_write_preserves_readonly_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        fs::write(&path, ORIGINAL).unwrap();
        let original_permissions = fs::metadata(&path).unwrap().permissions();
        let mut readonly = original_permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();

        atomic_write(&path, REPLACEMENT).unwrap();

        assert!(fs::metadata(&path).unwrap().permissions().readonly());
        assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
        fs::set_permissions(path, original_permissions).unwrap();
    }

    #[test]
    fn ephemeral_root_is_removed_with_its_guard() {
        let persistent_root = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let persistent = StateDir::from_path(persistent_root.path().to_path_buf());
        let (state_dir, guard) = StateDir::ephemeral_in(&persistent, parent.path()).unwrap();
        let volatile = state_dir.path().to_path_buf();

        assert!(volatile.is_dir());
        assert_eq!(state_dir.persistent_path(), persistent.path());

        drop(guard);
        assert!(!volatile.exists());
    }

    #[test]
    fn an_ephemeral_root_is_found_from_above_and_from_inside() {
        let persistent_root = tempfile::tempdir().unwrap();
        let persistent = StateDir::from_path(persistent_root.path().to_path_buf());
        let (state_dir, _guard) = StateDir::ephemeral_beside(&persistent).unwrap();
        let root = fs::canonicalize(state_dir.path()).unwrap();

        assert_eq!(
            ephemeral_root_of(&root.join(TOOL_OUTPUT)),
            Some(root.clone())
        );
        assert!(ephemeral_roots_below(root.parent().unwrap()).contains(&root));
        assert_eq!(ephemeral_roots_below(&root), Vec::<PathBuf>::new());
    }

    /// macOS keeps its temp directory below `/var -> /private/var`.
    #[cfg(unix)]
    #[test]
    fn an_ephemeral_root_below_a_linked_parent_opens_the_session_database() {
        let root = tempfile::tempdir().unwrap();
        let persistent = StateDir::from_path(root.path().to_path_buf());
        let target = root.path().join(LINK_TARGET);
        let linked = root.path().join(LINK_NAME);
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &linked).unwrap();

        let (state_dir, _guard) = StateDir::ephemeral_in(&persistent, &linked).unwrap();

        sessions::SessionDatabase::open_state(&state_dir).unwrap();
    }

    #[test]
    fn ephemeral_session_data_leaves_no_persistent_trace() {
        let tmp = tempfile::tempdir().unwrap();
        let persistent = tmp.path().join("persistent");
        let volatile = tmp.path().join("volatile");
        fs::create_dir(&persistent).unwrap();
        let persistent_dir = StateDir::from_path(persistent.clone());
        let database = sessions::SessionDatabase::open_state(&persistent_dir).unwrap();
        assert!(database.session_facts(None).unwrap().is_empty());
        drop(database);
        let before = tree_entries(&persistent);
        let state_dir = StateDir::split(volatile.clone(), persistent.clone());

        let mut session = sessions::Session::<TestMessage, (), serde_json::Value>::new("test", CWD);
        let session_id = session.id;
        session.save(&state_dir).unwrap();
        let outputs = tool_outputs::ToolOutputStore::new(state_dir.clone());
        let output = outputs.put(session_id, TOOL_OUTPUT).unwrap();
        let mut history = input_history::InputHistory::load(&state_dir, 10);
        history.push("prompt".into());
        prompt_stash::PromptStash::open(&state_dir)
            .unwrap()
            .push(prompt_stash::StashDraft {
                text: "draft".into(),
                cwd: CWD.into(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(tree_entries(&persistent), before, "{PERSISTENT_TRACE}");
        let database = sessions::SessionDatabase::open_state(&persistent_dir).unwrap();
        assert!(
            database.session_facts(None).unwrap().is_empty(),
            "{PERSISTENT_TRACE}"
        );
        assert!(
            database
                .state_get::<serde_json::Value>(state::SCOPE_GLOBAL, INPUT_HISTORY_KEY)
                .unwrap()
                .is_none(),
            "{PERSISTENT_TRACE}"
        );
        assert!(
            database
                .state_get::<serde_json::Value>(state::SCOPE_GLOBAL, PROMPT_STASH_KEY)
                .unwrap()
                .is_none(),
            "{PERSISTENT_TRACE}"
        );
        assert!(volatile.join(sessions::SESSIONS_DB_FILE).is_file());
        assert_eq!(
            outputs.load_text(session_id, output.id).unwrap(),
            TOOL_OUTPUT
        );
    }

    #[test]
    fn atomic_write_permissions_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        fs::write(&path, ORIGINAL).unwrap();

        atomic_write_permissions(&path, REPLACEMENT, OWNER_ONLY_FILE_MODE).unwrap();

        assert_eq!(fs::read(path).unwrap(), REPLACEMENT);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_creates_owner_only_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");

        atomic_write(&path, ORIGINAL).unwrap();

        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & FILE_MODE_MASK,
            OWNER_ONLY_FILE_MODE
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_preserves_destination_permissions() {
        const MODE: u32 = 0o640;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        fs::write(&path, ORIGINAL).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(MODE)).unwrap();

        atomic_write(&path, REPLACEMENT).unwrap();

        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & FILE_MODE_MASK,
            MODE
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_cleans_up_temp_after_replacement_failure() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("destination");
        fs::create_dir(&destination).unwrap();

        assert!(atomic_write(&destination, REPLACEMENT).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
