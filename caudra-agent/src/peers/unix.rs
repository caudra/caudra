use std::collections::BTreeSet;
use std::env;
use std::ffi::{CString, OsString};
use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_io::{Async, Timer};
use async_lock::Semaphore;
use caudra_storage::id::SessionId;
use futures_lite::{AsyncReadExt, AsyncWriteExt, future};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::release::{TERMINAL_GONE, deadline_ms};
use super::topics::validate_patterns;
use super::work::valid_memberships;
use super::{
    Delivery, HostInner, MAX_FRAME_BYTES, MAX_LABEL_BYTES, MAX_PATH_BYTES, MAX_SESSIONS,
    NOT_LISTED, OLDER_RECIPIENT, PROTOCOL_VERSION, PeerInfo, PeerSession, RELEASE_LIMIT,
    RELEASE_TIMED_OUT, RELEASE_UNSAVED_EDITS, ReleaseFailure, ReleaseWhen, Request, Response,
    Route, STATUS_HELD, STATUS_QUEUED, STATUS_RATE_LIMITED, STATUS_REFUSED, STATUS_UNAVAILABLE,
    STATUS_UNKNOWN, SendReceipt, lock, valid_handle, valid_token,
};

const DIRECTORY_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;
const PERMISSION_MASK: u32 = 0o7777;
const STICKY_BIT: u32 = 0o1000;
const MAX_SOCKET_PATH: usize = 103;
const MAX_MANIFEST_BYTES: u64 = 1024;
/// The hosts taking messages that discovery lists before it is partial.
const MAX_HOSTS: usize = 32;
const MAX_DIRECTORY_ENTRIES: usize = 256;
/// The sessions taking messages that discovery lists before it is partial.
const MAX_PEERS: usize = 128;
/// The sessions that only say what they do that discovery lists; it skips
/// the rest.
pub(super) const MAX_SHOWN_PEERS: usize = 128;
/// The hosts discovery asks at once, each holding a descriptor until it
/// answers. A host that listens has a socket and a manifest, so at most half
/// of [`MAX_DIRECTORY_ENTRIES`] can keep a query waiting for [`IO_TIMEOUT`],
/// and they all answer within two rounds, inside [`DISCOVERY_TIMEOUT`].
const MAX_QUERIES: usize = 64;
const MAX_CONNECTIONS: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a socket with no manifest is kept while it refuses, which a
/// socket bound a moment before its host listens on it does.
const UNLISTENED_GRACE: Duration = IO_TIMEOUT;
const TIMEOUT: &str = "Local peer transport timed out";
const HUNG_UP: &str = "The recipient hung up without answering";
pub(super) const PARTIAL: &str =
    "Peer discovery is partial: registry, response, or time limit reached";
const UNSAFE_ENTRY: &str = "Peer runtime entry has unsafe ownership, permissions, or type";
const SOCKET_SUFFIX: &str = ".sock";
const MANIFEST_SUFFIX: &str = ".json";
const NAMES_DIRECTORY: &str = "names";
const LOCK_SUFFIX: &str = ".lock";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    incarnation: String,
    socket: String,
}

/// The private directory where every host publishes its manifest and socket.
#[derive(Clone)]
pub(super) struct Directory {
    path: PathBuf,
    identity: Metadata,
}

pub(super) struct Endpoint {
    directory: Directory,
    socket: PathBuf,
    socket_identity: Metadata,
    manifest: PathBuf,
    manifest_identity: Metadata,
    /// The manifest, locked while this host lives, so no bind prunes it.
    _alive: File,
}

fn uid() -> u32 {
    // SAFETY: geteuid has no arguments or memory preconditions.
    unsafe { libc::geteuid() }
}

fn same_file(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn private(metadata: &Metadata, directory: bool) -> Result<(), String> {
    let expected = if directory { DIRECTORY_MODE } else { FILE_MODE };
    if metadata.uid() != uid()
        || metadata.mode() & PERMISSION_MASK != expected
        || (directory && !metadata.is_dir())
    {
        return Err(UNSAFE_ENTRY.into());
    }
    Ok(())
}

fn c_string(path: &Path) -> Result<CString, String> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "Peer runtime path contains a NUL byte".into())
}

fn checked_directory(path: &Path) -> Result<File, String> {
    if !path.is_absolute() {
        return Err("Peer runtime directory must be absolute".into());
    }
    let mut current = File::open("/").map_err(|error| error.to_string())?;
    for component in path.components() {
        match component {
            Component::RootDir => continue,
            Component::Normal(name) => {
                let name = CString::new(name.as_bytes()).map_err(|error| error.to_string())?;
                // SAFETY: the directory fd and terminated component remain live for openat.
                let fd = unsafe {
                    libc::openat(
                        current.as_raw_fd(),
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                    )
                };
                if fd < 0 {
                    return Err(io::Error::last_os_error().to_string());
                }
                // SAFETY: successful openat returned a new owned fd.
                current = unsafe { File::from_raw_fd(fd) };
                let metadata = current.metadata().map_err(|error| error.to_string())?;
                let writable = metadata.mode() & 0o022 != 0;
                let root_sticky = metadata.uid() == 0 && metadata.mode() & STICKY_BIT != 0;
                if (metadata.uid() != 0 && metadata.uid() != uid()) || (writable && !root_sticky) {
                    return Err(UNSAFE_ENTRY.into());
                }
            }
            _ => return Err("Peer runtime path cannot contain parent components".into()),
        }
    }
    Ok(current)
}

fn make_private_directory(path: &Path) -> Result<PathBuf, String> {
    let parent = checked_directory(path.parent().ok_or(UNSAFE_ENTRY)?)?;
    let name = c_string(Path::new(path.file_name().ok_or(UNSAFE_ENTRY)?))?;
    // SAFETY: parent fd and the terminated basename are valid for mkdirat.
    let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), libc::S_IRWXU) };
    if result != 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
        return Err(io::Error::last_os_error().to_string());
    }
    let directory = checked_directory(path)?;
    private(
        &directory.metadata().map_err(|error| error.to_string())?,
        true,
    )?;
    Ok(path.to_owned())
}

pub(super) fn runtime_directory() -> Result<PathBuf, String> {
    let namespace =
        caudra_storage::paths::active_app_dir_name().map_err(|error| error.to_string())?;
    let hash = Sha256::digest(namespace.as_bytes());
    let namespace: String = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    let name = format!("caudra-peers-{}-{namespace}", uid());
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        let runtime = PathBuf::from(runtime);
        let path = runtime.join(&name);
        if path.as_os_str().len() + 1 + 32 + SOCKET_SUFFIX.len() <= MAX_SOCKET_PATH
            && checked_directory(&runtime)
                .and_then(|file| {
                    private(&file.metadata().map_err(|error| error.to_string())?, true)
                })
                .is_ok()
        {
            return make_private_directory(&path);
        }
    }
    // Never use TMPDIR: Caudra redirects it to the agent-authorized scratch tree.
    let temporary = Path::new("/tmp")
        .canonicalize()
        .map_err(|error| error.to_string())?;
    make_private_directory(&temporary.join(name))
}

impl Directory {
    pub(super) fn open(path: PathBuf) -> Result<Self, String> {
        let identity = checked_directory(&path)?
            .metadata()
            .map_err(|error| error.to_string())?;
        private(&identity, true)?;
        Ok(Self { path, identity })
    }

    /// Reopens the directory, provided it is still the private one opened.
    fn verify(&self) -> Result<File, String> {
        let file = checked_directory(&self.path)?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        private(&metadata, true)?;
        if !same_file(&self.identity, &metadata) {
            return Err(UNSAFE_ENTRY.into());
        }
        Ok(file)
    }

    fn read_manifest(&self, host: &str) -> Result<Manifest, String> {
        if !valid_token(host) {
            return Err("Invalid host incarnation".into());
        }
        let directory = self.verify()?;
        let name = c_string(Path::new(&format!("{host}{MANIFEST_SUFFIX}")))?;
        // SAFETY: both fd and terminated basename remain valid for openat.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        // SAFETY: successful openat returns a new owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        private(&metadata, false)?;
        if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
            return Err(UNSAFE_ENTRY.into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err("Oversized peer manifest".into());
        }
        let manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if manifest.version != PROTOCOL_VERSION
            || manifest.incarnation != host
            || manifest.socket != format!("{host}{SOCKET_SUFFIX}")
        {
            return Err("Unsupported or inconsistent peer manifest".into());
        }
        Ok(manifest)
    }

    /// `None` when another open description holds the lock. Lock files are
    /// never removed: unlinking one that another process is about to lock
    /// would let two sessions hold the same name.
    pub(super) fn lock_handle(&self, handle: &str) -> Result<Option<File>, String> {
        self.verify()?;
        let names = make_private_directory(&self.path.join(NAMES_DIRECTORY))?;
        let directory = checked_directory(&names)?;
        let name = c_string(Path::new(&format!("{handle}{LOCK_SUFFIX}")))?;
        // SAFETY: the directory fd and terminated basename remain valid for openat.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                FILE_MODE as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        // SAFETY: successful openat returns a new owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        private(&metadata, false)?;
        if !metadata.is_file() {
            return Err(UNSAFE_ENTRY.into());
        }
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.to_string()),
        }
    }

    async fn connect(&self, host: &str) -> Result<Async<UnixStream>, String> {
        let manifest = self.read_manifest(host)?;
        let path = self.path.join(manifest.socket);
        let before = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        private(&before, false)?;
        if !before.file_type().is_socket() {
            return Err(UNSAFE_ENTRY.into());
        }
        let stream = Async::<UnixStream>::connect(&path)
            .await
            .map_err(|error| error.to_string())?;
        self.verify()?;
        let after = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if !same_file(&before, &after) {
            return Err(UNSAFE_ENTRY.into());
        }
        private(&after, false)?;
        check_peer_uid(stream.get_ref())?;
        Ok(stream)
    }

    /// Removes what each host gone without cleaning up left among `names`,
    /// this directory's entries, as [`Self::prune_host`] judges it. Reads at
    /// most [`MAX_DIRECTORY_ENTRIES`] names, and judges each host they name
    /// once, by its manifest or its socket, so a bind prunes every host the
    /// names it read mention, whichever of its two entries comes first,
    /// except `own`, the binding host, whose socket a probe would leave a
    /// dead connection on. `directory` is the verified descriptor of this
    /// one.
    fn prune_stale(&self, directory: &File, own: &str, names: impl Iterator<Item = OsString>) {
        let pruned = mentioned_hosts(names)
            .iter()
            .filter(|host| *host != own && self.prune_host(directory, host))
            .count();
        if pruned > 0 {
            tracing::debug!(pruned, directory = %self.path.display(), "Pruned stale peer manifests");
        }
    }

    /// Removes `host`'s manifest, then its socket, once it is gone: no
    /// process holds the manifest's lock, which every host holds while it
    /// lives, and nothing listens on the socket. Both are needed: a host
    /// whose listen queue is full refuses a connection on macOS, and a host
    /// from before the lock holds none. A host listens before it publishes
    /// and incarnations are random, so a socket without a manifest goes
    /// once nothing listens on it, but only past [`UNLISTENED_GRACE`], since
    /// a host binds its socket a moment before it listens on it. A manifest
    /// that is not a plain file, a symlink included, keeps both.
    fn prune_host(&self, directory: &File, host: &str) -> bool {
        let manifest = format!("{host}{MANIFEST_SUFFIX}");
        let socket = format!("{host}{SOCKET_SUFFIX}");
        let socket_path = self.path.join(&socket);
        let held = match open_at(directory, &manifest) {
            Ok(file) => match file.metadata() {
                Ok(metadata) if metadata.is_file() && file.try_lock().is_ok() => Some(file),
                _ => return false,
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return false,
        };
        if held.is_none() && !older_than(&socket_path, UNLISTENED_GRACE) {
            return false;
        }
        if !nothing_listens(&socket_path) {
            return false;
        }
        if held.is_some() && unlink_at(directory, Path::new(&manifest)).is_err() {
            return false;
        }
        unlink_at(directory, Path::new(&socket)).is_ok() || held.is_some()
    }
}

/// The hosts the first [`MAX_DIRECTORY_ENTRIES`] of `names` name, by a
/// manifest or a socket, each once.
fn mentioned_hosts(names: impl Iterator<Item = OsString>) -> BTreeSet<String> {
    names
        .take(MAX_DIRECTORY_ENTRIES)
        .filter_map(|name| {
            let name = name.to_str()?;
            let host = name
                .strip_suffix(MANIFEST_SUFFIX)
                .or_else(|| name.strip_suffix(SOCKET_SUFFIX))?;
            valid_token(host).then(|| host.to_owned())
        })
        .collect()
}

/// Opens `name` inside `directory` to read, never following a symlink.
fn open_at(directory: &File, name: &str) -> io::Result<File> {
    let name = CString::new(name).map_err(io::Error::other)?;
    // SAFETY: the directory fd and terminated basename remain valid for openat.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful openat returns a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Whether `socket` is missing, or is a socket that refuses a connection at
/// once. A symlink, a connection that succeeds or waits, and any other error
/// say something may listen.
fn nothing_listens(socket: &Path) -> bool {
    match fs::symlink_metadata(socket) {
        Err(error) => error.kind() == io::ErrorKind::NotFound,
        Ok(metadata) if metadata.file_type().is_socket() => matches!(
            future::block_on(future::poll_once(Async::<UnixStream>::connect(socket))),
            Some(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused
        ),
        Ok(_) => false,
    }
}

/// Whether `entry`, never followed, was last modified at least `grace` ago.
/// One that is missing, or modified in the future, is not.
fn older_than(entry: &Path, grace: Duration) -> bool {
    fs::symlink_metadata(entry)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age >= grace))
}

/// Unlinks `name` inside `directory`, never following a symlink.
fn unlink_at(directory: &File, name: &Path) -> Result<(), String> {
    let name = c_string(name)?;
    // SAFETY: the directory fd and terminated basename remain valid for unlinkat.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(())
}

impl Endpoint {
    pub(super) fn bind(
        directory: Directory,
        incarnation: &str,
    ) -> Result<(Self, Async<UnixListener>), String> {
        let dir = directory.verify()?;
        let socket_name = format!("{incarnation}{SOCKET_SUFFIX}");
        let socket = directory.path.join(&socket_name);
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            return Err("Peer Unix socket path exceeds the platform limit".into());
        }
        let listener = UnixListener::bind(&socket)
            .map_err(|error| format!("Cannot bind local peer socket: {error}"))?;
        let socket_identity = fs::symlink_metadata(&socket).map_err(|error| error.to_string())?;
        if !socket_identity.file_type().is_socket() || socket_identity.uid() != uid() {
            return Err(UNSAFE_ENTRY.into());
        }
        let socket_component = c_string(Path::new(&socket_name))?;
        // SAFETY: the directory fd and socket basename are live. NOFOLLOW ensures
        // a replacement symlink cannot cause chmod outside this private directory.
        let changed = unsafe {
            libc::fchmodat(
                dir.as_raw_fd(),
                socket_component.as_ptr(),
                libc::S_IRUSR | libc::S_IWUSR,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if changed != 0 {
            remove_owned(&socket, &socket_identity);
            return Err(io::Error::last_os_error().to_string());
        }
        let current = fs::symlink_metadata(&socket).map_err(|error| error.to_string())?;
        if !same_file(&socket_identity, &current) {
            return Err(UNSAFE_ENTRY.into());
        }
        private(&current, false)?;
        if let Ok(entries) = fs::read_dir(&directory.path) {
            directory.prune_stale(
                &dir,
                incarnation,
                entries.map_while(Result::ok).map(|entry| entry.file_name()),
            );
        }
        let manifest = directory
            .path
            .join(format!("{incarnation}{MANIFEST_SUFFIX}"));
        let temporary = directory.path.join(format!("{incarnation}.tmp"));
        let published = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(FILE_MODE)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&temporary)
                .map_err(|error| error.to_string())?;
            let identity = file.metadata().map_err(|error| error.to_string())?;
            private(&identity, false)?;
            file.try_lock().map_err(|error| error.to_string())?;
            let bytes = serde_json::to_vec(&Manifest {
                version: PROTOCOL_VERSION,
                incarnation: incarnation.into(),
                socket: socket_name,
            })
            .map_err(|error| error.to_string())?;
            let published = file
                .write_all(&bytes)
                .and_then(|()| fs::hard_link(&temporary, &manifest));
            remove_owned(&temporary, &identity);
            published.map_err(|error| error.to_string())?;
            Ok::<_, String>((file, identity))
        })();
        let (alive, manifest_identity) = match published {
            Ok(published) => published,
            Err(error) => {
                remove_owned(&socket, &socket_identity);
                return Err(error);
            }
        };
        let endpoint = Self {
            directory,
            socket,
            socket_identity,
            manifest,
            manifest_identity,
            _alive: alive,
        };
        let listener = Async::new(listener).map_err(|error| error.to_string())?;
        Ok((endpoint, listener))
    }

    pub(super) fn directory(&self) -> &Directory {
        &self.directory
    }
}

fn remove_owned(path: &Path, identity: &Metadata) {
    if fs::symlink_metadata(path).is_ok_and(|current| {
        same_file(&current, identity) && current.uid() == uid() && !current.file_type().is_symlink()
    }) {
        let _ = fs::remove_file(path);
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self.directory.verify().is_ok() {
            remove_owned(&self.manifest, &self.manifest_identity);
            remove_owned(&self.socket, &self.socket_identity);
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn check_peer_uid(stream: &UnixStream) -> Result<(), String> {
    let mut credential = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: both output buffers match the supplied lengths and remain live.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credential as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    if length as usize != size_of::<libc::ucred>() || credential.uid != uid() {
        return Err("Local peer socket belongs to another OS user".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn check_peer_uid(stream: &UnixStream) -> Result<(), String> {
    let mut peer_uid = 0;
    let mut peer_gid = 0;
    // SAFETY: getpeereid receives valid output pointers and a live socket fd.
    let result = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut peer_uid, &mut peer_gid) };
    if result != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    if peer_uid != uid() {
        return Err("Local peer socket belongs to another OS user".into());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn check_peer_uid(_stream: &UnixStream) -> Result<(), String> {
    Err("Local peer credentials are unsupported on this Unix platform".into())
}

async fn read_frame<T: DeserializeOwned>(stream: &mut Async<UnixStream>) -> Result<T, String> {
    let mut length = [0_u8; 4];
    stream
        .read_exact(&mut length)
        .await
        .map_err(|error| error.to_string())?;
    read_body(stream, length).await
}

/// The response to a request, or `None` when the peer hung up without
/// writing a byte, as a peer does with a request it cannot read.
async fn read_response(stream: &mut Async<UnixStream>) -> Result<Option<Response>, String> {
    let mut length = [0_u8; 4];
    let (first, rest) = length.split_at_mut(1);
    if stream
        .read(first)
        .await
        .map_err(|error| error.to_string())?
        == 0
    {
        return Ok(None);
    }
    stream
        .read_exact(rest)
        .await
        .map_err(|error| error.to_string())?;
    read_body(stream, length).await.map(Some)
}

/// The rest of a frame whose length prefix was `length`.
async fn read_body<T: DeserializeOwned>(
    stream: &mut Async<UnixStream>,
    length: [u8; 4],
) -> Result<T, String> {
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err("Peer JSON frame exceeds the 64 KiB limit".into());
    }
    let mut bytes = vec![0; length];
    stream
        .read_exact(&mut bytes)
        .await
        .map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| format!("Invalid peer JSON frame: {error}"))
}

async fn write_frame<T: Serialize>(
    stream: &mut Async<UnixStream>,
    value: &T,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err("Peer JSON frame exceeds the 64 KiB limit".into());
    }
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .map_err(|error| error.to_string())?;
    stream
        .write_all(&bytes)
        .await
        .map_err(|error| error.to_string())?;
    stream.flush().await.map_err(|error| error.to_string())
}

async fn timeout<T>(
    duration: Duration,
    operation: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    future::race(operation, async {
        Timer::after(duration).await;
        Err(TIMEOUT.into())
    })
    .await
}

struct ConnectionPermit(Arc<AtomicUsize>);

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn listen(host: Weak<HostInner>, listener: Async<UnixListener>) -> smol::Task<()> {
    smol::spawn(async move {
        let active = Arc::new(AtomicUsize::new(0));
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            if active
                .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    (count < MAX_CONNECTIONS).then_some(count + 1)
                })
                .is_err()
            {
                continue;
            }
            let permit = ConnectionPermit(active.clone());
            let host = host.clone();
            smol::spawn(async move {
                let _permit = permit;
                let Ok(request) = timeout(IO_TIMEOUT, async {
                    check_peer_uid(stream.get_ref())?;
                    read_frame(&mut stream).await
                })
                .await
                else {
                    return;
                };
                let Some(host) = host.upgrade() else {
                    return;
                };
                // A take-over waits on this process's loop, up to its own
                // deadline or until the asker hangs up, which leaves the
                // request abandoned; everything else answers at once.
                let response = match request {
                    Request::Release {
                        version,
                        host: incarnation,
                        session,
                        when,
                        deadline_ms,
                    } if version == PROTOCOL_VERSION && incarnation == host.incarnation => {
                        let hung_up = async {
                            let _ = (&stream).read(&mut [0; 1]).await;
                            None
                        };
                        let Some(response) = future::or(
                            async { Some(host.release(session, when, deadline_ms).await) },
                            hung_up,
                        )
                        .await
                        else {
                            return;
                        };
                        response
                    }
                    request => host.handle(request),
                };
                drop(host);
                let _ = timeout(IO_TIMEOUT, write_frame(&mut stream, &response)).await;
            })
            .detach();
        }
    })
}

pub(super) async fn send(session: &PeerSession, delivery: Delivery, epoch: u64) -> SendReceipt {
    let automation = delivery.sender.automation.is_some();
    deliver(session.0.host.endpoint.directory(), delivery, || {
        let state = lock(&session.0.state);
        state.ensure_open()?;
        if state.epoch != epoch
            || (state.descriptor.blocked && !automation)
            || state.descriptor.mode.is_read_only()
        {
            return Err("Peer send invalidated by a session policy or workspace change".into());
        }
        Ok(())
    })
    .await
}

/// Delivers to the host `delivery.target` names. `before_write` runs once
/// connected, the last moment a sender can still withdraw the message.
pub(super) async fn deliver(
    directory: &Directory,
    delivery: Delivery,
    before_write: impl FnOnce() -> Result<(), String>,
) -> SendReceipt {
    let message_id = delivery.message_id.clone();
    let marked = delivery.sender.automation.is_some();
    let route = match Route::parse(&delivery.target) {
        Ok(route) => route,
        Err(reason) => return SendReceipt::new(STATUS_REFUSED, &message_id, Some(&reason)),
    };
    let request = Request::Send {
        version: PROTOCOL_VERSION,
        delivery: Box::new(delivery),
    };
    if !serde_json::to_vec(&request).is_ok_and(|bytes| bytes.len() <= MAX_FRAME_BYTES) {
        return SendReceipt::new(
            STATUS_REFUSED,
            &message_id,
            Some("Peer JSON frame exceeds the 64 KiB limit"),
        );
    }
    let mut written = false;
    let result = timeout(IO_TIMEOUT, async {
        let mut stream = directory.connect(&route.host).await?;
        before_write()?;
        // Any failure after the first write may have followed receiver admission.
        written = true;
        write_frame(&mut stream, &request).await?;
        match read_response(&mut stream).await? {
            Some(Response::Receipt { receipt })
                if receipt.message_id == message_id
                    && matches!(
                        receipt.status.as_str(),
                        STATUS_QUEUED | STATUS_HELD | STATUS_REFUSED | STATUS_RATE_LIMITED
                    ) =>
            {
                Ok(receipt)
            }
            Some(Response::Error { reason }) => {
                Ok(SendReceipt::new(STATUS_REFUSED, &message_id, Some(&reason)))
            }
            // An older peer cannot read the automation marker, so it hangs up.
            None if marked => Ok(SendReceipt::new(
                STATUS_REFUSED,
                &message_id,
                Some(OLDER_RECIPIENT),
            )),
            None => Err(HUNG_UP.into()),
            _ => Err("Invalid peer send response".into()),
        }
    })
    .await;
    result.unwrap_or_else(|reason| {
        SendReceipt::new(
            if written {
                STATUS_UNKNOWN
            } else {
                STATUS_UNAVAILABLE
            },
            &message_id,
            Some(&reason),
        )
    })
}

async fn list_peers(directory: &Directory, host: &str) -> Result<Response, String> {
    let mut stream = directory.connect(host).await?;
    write_frame(
        &mut stream,
        &Request::List {
            version: PROTOCOL_VERSION,
            host: host.to_owned(),
        },
    )
    .await?;
    read_frame::<Response>(&mut stream).await
}

/// Every host with a manifest in `directory`, by name.
fn hosts(directory: &Directory) -> Result<Vec<String>, String> {
    directory.verify()?;
    let mut hosts = Vec::new();
    for (index, entry) in fs::read_dir(&directory.path)
        .map_err(|error| error.to_string())?
        .enumerate()
    {
        if index >= MAX_DIRECTORY_ENTRIES {
            return Err(PARTIAL.into());
        }
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        let Some(host) = name
            .to_str()
            .and_then(|name| name.strip_suffix(MANIFEST_SUFFIX))
            .filter(|host| valid_token(host))
        else {
            continue;
        };
        hosts.push(host.to_owned());
    }
    hosts.sort();
    Ok(hosts)
}

/// Asks the host process `holder` runs to let go of `session`, as
/// [`super::release_session`] says. Only a host whose socket that process
/// listens on is asked. No listing is asked for first, so a frozen terminal
/// is asked too: its answer is waited for until the deadline, past which it
/// refuses to act once it wakes.
pub(super) async fn release(
    directory: &Directory,
    session: SessionId,
    holder: u32,
    when: ReleaseWhen,
    within: Duration,
) -> Result<Option<i64>, ReleaseFailure> {
    let within = within.min(RELEASE_LIMIT);
    let deadline_ms = deadline_ms(within);
    let asked = async {
        let hosts = hosts(directory).map_err(ReleaseFailure::Unavailable)?;
        let mut found = None;
        for host in hosts {
            let Ok(stream) = timeout(IO_TIMEOUT, directory.connect(&host)).await else {
                continue;
            };
            if peer_pid(stream.get_ref()).is_ok_and(|pid| pid == holder) {
                found = Some((host, stream));
                break;
            }
        }
        let (host, mut stream) = found.ok_or(ReleaseFailure::NotListed)?;
        let request = Request::Release {
            version: PROTOCOL_VERSION,
            host,
            session,
            when,
            deadline_ms,
        };
        write_frame(&mut stream, &request)
            .await
            .map_err(ReleaseFailure::Gone)?;
        match read_response(&mut stream)
            .await
            .map_err(ReleaseFailure::Gone)?
        {
            Some(Response::Released { write_version }) => Ok(write_version),
            Some(Response::Error { reason }) if reason == RELEASE_TIMED_OUT => {
                Err(ReleaseFailure::TimedOut)
            }
            Some(Response::Error { reason }) if reason == NOT_LISTED => {
                Err(ReleaseFailure::NotListed)
            }
            Some(Response::Error { reason }) if reason == RELEASE_UNSAVED_EDITS => {
                Err(ReleaseFailure::UnsavedEdits)
            }
            Some(Response::Error { reason }) if reason == TERMINAL_GONE => {
                Err(ReleaseFailure::Gone(reason))
            }
            Some(Response::Error { reason }) => Err(ReleaseFailure::Refused(reason)),
            None => Err(ReleaseFailure::Gone(HUNG_UP.into())),
            Some(_) => Err(ReleaseFailure::Unavailable(
                "Invalid peer release response".into(),
            )),
        }
    };
    future::race(asked, async {
        Timer::after(within).await;
        Err(ReleaseFailure::TimedOut)
    })
    .await
}

/// The process listening on the other end of `stream`.
#[cfg(target_os = "linux")]
fn peer_pid(stream: &UnixStream) -> Result<u32, String> {
    let mut credential = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: both output buffers match the supplied lengths and remain live.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credential as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    u32::try_from(credential.pid).map_err(|error| error.to_string())
}

#[cfg(target_os = "macos")]
fn peer_pid(stream: &UnixStream) -> Result<u32, String> {
    let mut pid: libc::pid_t = 0;
    let mut length = size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: the output buffer matches the supplied length and remains live.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    u32::try_from(pid).map_err(|error| error.to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn peer_pid(_stream: &UnixStream) -> Result<u32, String> {
    Err("Local peer processes are unnamed on this Unix platform".into())
}

/// Whether `peer`, as `host` listed it, is one of its sessions and within
/// what a peer may list.
fn listable(host: &str, peer: &PeerInfo) -> bool {
    Route::parse(&peer.target)
        .is_ok_and(|route| route.host == host && route.session == peer.session_id)
        && peer.name.len() <= MAX_LABEL_BYTES
        && peer.handle.as_deref().is_none_or(valid_handle)
        && peer.cwd.as_os_str().len() <= MAX_PATH_BYTES
        && validate_patterns(&peer.topics).is_ok()
        && valid_memberships(&peer.groups)
}

/// The sessions every host here lists. Up to [`MAX_QUERIES`] hosts are asked
/// at once, each within [`IO_TIMEOUT`], and one that is gone, refuses, or
/// does not answer in time is skipped, so a suspended terminal costs one
/// deadline and hides nothing else. Only hosts and sessions that take
/// messages count against [`MAX_HOSTS`] and [`MAX_PEERS`], so sessions that
/// only say what they do never make discovery partial: one that is not
/// valid, past its host's [`MAX_SESSIONS`], or past [`MAX_SHOWN_PEERS`] in
/// all, by host and then by session, is skipped. A reply that is not a
/// listing still is partial, as nothing before it says whether its host
/// takes messages.
pub(super) async fn discover(directory: &Directory) -> Result<Vec<PeerInfo>, String> {
    timeout(DISCOVERY_TIMEOUT, async {
        let hosts = hosts(directory)?;
        let slots = Arc::new(Semaphore::new(MAX_QUERIES));
        let queries: Vec<_> = hosts
            .into_iter()
            .map(|host| {
                let directory = directory.clone();
                let slots = Arc::clone(&slots);
                smol::spawn(async move {
                    let _slot = slots.acquire_arc().await;
                    let response = timeout(IO_TIMEOUT, list_peers(&directory, &host)).await;
                    (host, response)
                })
            })
            .collect();
        let mut peers = Vec::new();
        let mut messaging_hosts = 0;
        let mut messaging_peers = 0;
        let mut shown = 0;
        let mut skipped = 0;
        for query in queries {
            let (host, response) = query.await;
            match response {
                Ok(Response::Peers {
                    version,
                    peers: mut found,
                }) if version == PROTOCOL_VERSION => {
                    // Every closed terminal leaves its manifest behind, so only
                    // hosts that answer count against the cap.
                    let messaging = found.iter().filter(|peer| !peer.status_only).count();
                    if messaging > MAX_SESSIONS {
                        return Err(PARTIAL.into());
                    }
                    if messaging > 0 {
                        messaging_hosts += 1;
                        messaging_peers += messaging;
                    }
                    if messaging_hosts > MAX_HOSTS || messaging_peers > MAX_PEERS {
                        return Err(PARTIAL.into());
                    }
                    found.sort_by_key(|peer| peer.status_only.then_some(peer.session_id));
                    let mut listed = 0;
                    for peer in found {
                        let valid = listable(&host, &peer);
                        if !peer.status_only {
                            if !valid {
                                return Err("Invalid discovered peer metadata".into());
                            }
                        } else if !valid || listed == MAX_SESSIONS || shown == MAX_SHOWN_PEERS {
                            skipped += 1;
                            continue;
                        } else {
                            shown += 1;
                        }
                        listed += 1;
                        peers.push(peer);
                    }
                }
                // Stale manifests are expected after a crash, and a suspended
                // host never answers. Discovery skips both and removes nothing;
                // the next host to bind prunes those nothing listens on.
                Err(reason) => {
                    tracing::debug!(reason, host, "Peer discovery skipped unavailable host")
                }
                Ok(_) => return Err(PARTIAL.into()),
            }
        }
        if skipped > 0 {
            tracing::debug!(
                skipped,
                shown,
                "Peer discovery skipped sessions that only say what they do"
            );
        }
        Ok(peers)
    })
    .await
    .map_err(|error| {
        if error == TIMEOUT {
            PARTIAL.into()
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::{CString, OsString};
    use std::fs::{self, Permissions};
    use std::io;
    use std::mem;
    use std::ops::Not;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use async_io::Async;
    use caudra_config::InboundPolicy;
    use caudra_providers::PeerAudience;
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::PermissionMode;
    use futures_lite::{AsyncReadExt, AsyncWriteExt, future};
    use serde::{Deserialize, Serialize};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        DIRECTORY_MODE, Directory, Endpoint, FILE_MODE, IO_TIMEOUT, MANIFEST_SUFFIX,
        MAX_DIRECTORY_ENTRIES, MAX_FRAME_BYTES, MAX_HOSTS, MAX_LABEL_BYTES, MAX_SESSIONS,
        MAX_SHOWN_PEERS, Manifest, OLDER_RECIPIENT, PARTIAL, PERMISSION_MASK, PROTOCOL_VERSION,
        PeerInfo, Request, Response, SOCKET_SUFFIX, STATUS_HELD, STATUS_QUEUED,
        STATUS_RATE_LIMITED, STATUS_REFUSED, STATUS_UNKNOWN, SendReceipt, UNLISTENED_GRACE,
        UNSAFE_ENTRY, check_peer_uid, discover, make_private_directory, read_frame, uid,
        write_frame,
    };
    use crate::AgentMode;
    use crate::peers::tests::{descriptor, directory};
    use crate::peers::{
        MESSAGE_WORDS, PeerDescriptor, PeerHost, PeerSession, Route, SendFailureKind, SendOrigin,
        WireMode, lock, token, valid_name,
    };

    const UNKNOWN: &str = "unknown";
    const REFUSED: &str = "refused";
    const AUTOMATION: &str = "nightly-digest";
    const TEXT: &str = "The nightly build failed";
    const REQUEST_ID: &str = "automation:fire-1:0";
    /// Past the hosts one bind can prune within its enumeration cap, and
    /// past the cap a directory holding them all would reach.
    const GONE_HOSTS: usize = 200;
    /// Named as no incarnation is.
    const MISNAMED_HOST: &str = "not-a-host";
    /// Sessions a host lists past what it may.
    const PAST_A_HOSTS_CAP: usize = 4;
    /// The sessions listed first that a host may not list.
    const INVALID_LISTED: usize = 3;
    /// Hosts listed whole before the one the cap cuts through.
    const WHOLE_HOSTS: usize = 2;
    const WHOLE_HOST_SESSIONS: usize = 50;
    /// More than the cap leaves room for after the whole hosts.
    const CUT_HOST_SESSIONS: usize = 40;
    const INSERTED_SESSIONS: usize = 20;

    /// A send request as a peer from before the automation marker reads it.
    #[derive(Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum OlderRequest {
        Send {
            version: u32,
            delivery: OlderDelivery,
        },
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OlderDelivery {
        message_id: String,
        issued_ms: u64,
        target: String,
        sender: OlderSender,
        text: String,
        reply_to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_sender: Option<String>,
        #[serde(default, skip_serializing_if = "PeerAudience::is_direct")]
        audience: PeerAudience,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OlderSender {
        route: Route,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handle: Option<String>,
        canonical_cwd: Option<PathBuf>,
        mode: WireMode,
        permission_mode: PermissionMode,
        #[serde(default, skip_serializing_if = "Not::not")]
        external: bool,
    }

    /// How a recipient answers one send.
    enum Answer {
        Status(&'static str),
        /// A receipt for some other message.
        Mismatched,
        /// What a peer from before the automation marker answers, which
        /// reads ordinary traffic byte for byte.
        Older,
    }

    fn open(directory: &TempDir) -> Directory {
        Directory::open(directory.path().to_owned()).unwrap()
    }

    #[test]
    fn socket_credentials_confirm_same_uid() {
        let (first, second) = UnixStream::pair().unwrap();
        check_peer_uid(&first).unwrap();
        check_peer_uid(&second).unwrap();
    }

    #[test_case(0, b""; "empty_frame")]
    #[test_case(MAX_FRAME_BYTES as u32 + 1, b""; "oversized_frame")]
    #[test_case(1, b"x"; "malformed_json")]
    #[test_case(8, b"{}"; "incomplete_frame")]
    fn invalid_frames_fail_without_allocating_unbounded_buffers(length: u32, payload: &[u8]) {
        smol::block_on(async {
            let (first, second) = UnixStream::pair().unwrap();
            let mut first = Async::new(first).unwrap();
            let mut second = Async::new(second).unwrap();
            first.write_all(&length.to_be_bytes()).await.unwrap();
            first.write_all(payload).await.unwrap();
            drop(first);
            assert!(read_frame::<Request>(&mut second).await.is_err());
        });
    }

    #[test_case(DIRECTORY_MODE, true; "private")]
    #[test_case(0o1700, true; "private_sticky")]
    #[test_case(0o777, false; "shared_without_sticky")]
    #[test_case(0o2777, false; "shared_setgid_is_not_sticky")]
    #[test_case(0o1777, uid() == 0; "shared_sticky_requires_root")]
    fn directory_ancestry_respects_sticky_permissions(mode: u32, allowed: bool) {
        let parent = directory();
        chown(parent.path(), None, Some(unsafe { libc::getegid() })).unwrap();
        fs::set_permissions(parent.path(), Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            fs::metadata(parent.path()).unwrap().permissions().mode() & PERMISSION_MASK,
            mode
        );
        let child = parent.path().join("private");

        let result = make_private_directory(&child);
        if allowed {
            assert_eq!(result.unwrap(), child);
            assert_eq!(
                fs::metadata(&child).unwrap().permissions().mode() & PERMISSION_MASK,
                DIRECTORY_MODE
            );
        } else {
            assert_eq!(result.unwrap_err(), UNSAFE_ENTRY);
            assert!(!child.exists());
        }
        assert_eq!(
            fs::metadata(parent.path()).unwrap().permissions().mode() & PERMISSION_MASK,
            mode
        );
    }

    #[test]
    fn private_directory_modes_are_checked_without_repair() {
        let directory = directory();
        fs::set_permissions(directory.path(), Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            Directory::open(directory.path().to_owned())
                .err()
                .as_deref(),
            Some(UNSAFE_ENTRY)
        );
        assert_eq!(
            fs::metadata(directory.path()).unwrap().permissions().mode() & 0o777,
            0o755
        );
        fs::set_permissions(directory.path(), Permissions::from_mode(DIRECTORY_MODE)).unwrap();
        let link = directory.path().join("linked-directory");
        symlink(directory.path(), &link).unwrap();
        assert!(Directory::open(link).is_err());
    }

    #[test]
    fn symlinked_manifest_and_socket_are_rejected_and_not_removed() {
        smol::block_on(async {
            let directory = directory();
            let id = token().unwrap();
            let (endpoint, _listener) = Endpoint::bind(open(&directory), &id).unwrap();
            let socket = endpoint.socket.clone();
            let manifest = endpoint.manifest.clone();
            let saved = directory.path().join("saved-manifest");
            fs::rename(&manifest, &saved).unwrap();
            symlink(&saved, &manifest).unwrap();
            assert!(endpoint.directory.read_manifest(&id).is_err());
            fs::remove_file(&manifest).unwrap();
            fs::rename(&saved, &manifest).unwrap();
            fs::remove_file(&socket).unwrap();
            symlink(&manifest, &socket).unwrap();
            assert!(endpoint.directory.connect(&id).await.is_err());
            drop(endpoint);
            assert!(
                fs::symlink_metadata(&socket)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        });
    }

    #[test]
    fn only_the_owner_can_reach_a_bound_socket() {
        let directory = directory();
        let (endpoint, _listener) = Endpoint::bind(open(&directory), &token().unwrap()).unwrap();

        let mode = |path: &Path| fs::symlink_metadata(path).unwrap().mode() & PERMISSION_MASK;

        assert_eq!(mode(&endpoint.socket), FILE_MODE);
        assert_eq!(mode(&endpoint.manifest), FILE_MODE);
        assert_eq!(mode(directory.path()), DIRECTORY_MODE);
    }

    #[test]
    fn manifest_mode_is_checked_before_reading() {
        let directory = directory();
        let id = token().unwrap();
        let (endpoint, _listener) = Endpoint::bind(open(&directory), &id).unwrap();
        fs::set_permissions(&endpoint.manifest, Permissions::from_mode(0o644)).unwrap();
        assert!(endpoint.directory.read_manifest(&id).is_err());
        fs::set_permissions(&endpoint.manifest, Permissions::from_mode(FILE_MODE)).unwrap();
        assert!(endpoint.directory.read_manifest(&id).is_ok());
    }

    #[test]
    fn discovery_reports_registry_limit() {
        let directory = directory();
        let (endpoint, _listener) = Endpoint::bind(open(&directory), &token().unwrap()).unwrap();
        for index in 0..MAX_DIRECTORY_ENTRIES {
            fs::write(directory.path().join(format!("unrelated-{index}")), []).unwrap();
        }
        assert_eq!(
            smol::block_on(discover(&endpoint.directory)).unwrap_err(),
            PARTIAL
        );
    }

    /// Leaves what a host named `host` that went without cleaning up leaves:
    /// its manifest and a socket nothing listens on. Nothing binds meanwhile,
    /// so nothing prunes.
    fn left_by(directory: &TempDir, host: &str) -> (PathBuf, PathBuf) {
        let (manifest, socket, listener) = published_by(directory, host);
        drop(listener);
        (manifest, socket)
    }

    /// What a host named `host` publishes, as one from before the lock does:
    /// its manifest, unlocked, and the socket it listens on.
    fn published_by(directory: &TempDir, host: &str) -> (PathBuf, PathBuf, UnixListener) {
        let socket = directory.path().join(format!("{host}{SOCKET_SUFFIX}"));
        let listener = UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, Permissions::from_mode(FILE_MODE)).unwrap();
        let manifest = directory.path().join(format!("{host}{MANIFEST_SUFFIX}"));
        let written = Manifest {
            version: PROTOCOL_VERSION,
            incarnation: host.to_owned(),
            socket: format!("{host}{SOCKET_SUFFIX}"),
        };
        fs::write(&manifest, serde_json::to_vec(&written).unwrap()).unwrap();
        fs::set_permissions(&manifest, Permissions::from_mode(FILE_MODE)).unwrap();
        (manifest, socket, listener)
    }

    fn gone_host(directory: &TempDir) -> (PathBuf, PathBuf) {
        left_by(directory, &token().unwrap())
    }

    fn live_host(directory: &TempDir) -> (PeerHost, PeerSession) {
        let host =
            PeerHost::start_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0))).unwrap();
        let session = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        (host, session)
    }

    fn bind_another(directory: &TempDir) -> (Endpoint, Async<UnixListener>) {
        Endpoint::bind(open(directory), &token().unwrap()).unwrap()
    }

    fn present(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }

    #[test]
    fn hosts_gone_since_the_last_bind_do_not_hide_live_ones() {
        let directory = directory();
        let (_host, session) = live_host(&directory);
        for _ in 0..=MAX_HOSTS {
            gone_host(&directory);
        }

        let peers = smol::block_on(discover(&open(&directory))).unwrap();

        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].session_id, session.session_id());
    }

    #[test_case(false; "refusing_socket")]
    #[test_case(true; "missing_socket")]
    fn a_gone_host_is_pruned_at_bind(socket_removed: bool) {
        let directory = directory();
        let (manifest, socket) = gone_host(&directory);
        if socket_removed {
            fs::remove_file(&socket).unwrap();
        }

        let _bound = bind_another(&directory);

        assert!(!present(&manifest));
        assert!(!present(&socket));
    }

    #[test]
    fn a_live_host_is_kept_at_bind() {
        let directory = directory();
        let (live, _listener) = bind_another(&directory);

        let _bound = bind_another(&directory);

        assert!(present(&live.manifest));
        assert!(present(&live.socket));
    }

    /// A live host whose socket refuses, as one whose listen queue is full
    /// does on macOS, holds its manifest's lock, so a bind keeps it.
    #[test]
    fn a_live_host_whose_socket_refuses_is_kept_at_bind() {
        let directory = directory();
        let (live, _listener) = bind_another(&directory);
        fs::remove_file(&live.socket).unwrap();
        drop(UnixListener::bind(&live.socket).unwrap());

        let _bound = bind_another(&directory);

        assert!(present(&live.manifest));
        assert!(present(&live.socket));
    }

    /// A host from before the lock holds none, so only its listening socket
    /// keeps it.
    #[test]
    fn a_host_from_before_the_lock_is_kept_while_it_listens() {
        let directory = directory();
        let (manifest, socket, _listener) = published_by(&directory, &token().unwrap());

        let _bound = bind_another(&directory);

        assert!(present(&manifest));
        assert!(present(&socket));
    }

    /// A socket bound and not listened on yet, as a host's is for a moment
    /// before it publishes, the way one bound by a host that went refuses.
    fn bound_not_listening(socket: &Path) -> OwnedFd {
        // SAFETY: socket has no memory preconditions.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        assert!(fd >= 0, "{}", io::Error::last_os_error());
        // SAFETY: a successful socket returns a new owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: sockaddr_un is plain data, valid when zeroed.
        let mut address: libc::sockaddr_un = unsafe { mem::zeroed() };
        address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).unwrap();
        for (slot, &byte) in address
            .sun_path
            .iter_mut()
            .zip(socket.as_os_str().as_bytes())
        {
            *slot = libc::c_char::from_ne_bytes([byte]);
        }
        let length = libc::socklen_t::try_from(mem::size_of::<libc::sockaddr_un>()).unwrap();
        // SAFETY: the descriptor is live and the address outlives the call.
        let bound = unsafe { libc::bind(fd.as_raw_fd(), (&raw const address).cast(), length) };
        assert_eq!(bound, 0, "{}", io::Error::last_os_error());
        fd
    }

    /// Sets `entry`'s modification time `by` into the past, never following it.
    fn age(entry: &Path, by: Duration) {
        let since = (SystemTime::now() - by).duration_since(UNIX_EPOCH).unwrap();
        let time = libc::timespec {
            tv_sec: libc::time_t::try_from(since.as_secs()).unwrap(),
            tv_nsec: since.subsec_nanos().into(),
        };
        let path = CString::new(entry.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path is terminated and the times outlive the call.
        let changed = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                path.as_ptr(),
                [time, time].as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        assert_eq!(changed, 0, "{}", io::Error::last_os_error());
    }

    /// A socket with no manifest that refuses goes once it is older than a
    /// host takes from binding to listening, and stays while it is younger.
    #[test_case(true; "older_than_the_grace")]
    #[test_case(false; "bound_a_moment_ago")]
    fn a_socket_without_a_manifest_is_pruned_once_nothing_listens_past_its_grace(old: bool) {
        let directory = directory();
        let orphan = directory
            .path()
            .join(format!("{}{SOCKET_SUFFIX}", token().unwrap()));
        let _bound_only = bound_not_listening(&orphan);
        if old {
            age(&orphan, UNLISTENED_GRACE * 2);
        }

        let _bound = bind_another(&directory);

        assert_eq!(present(&orphan), !old);
    }

    #[test]
    fn entries_not_named_as_a_host_or_symlinked_are_kept_at_bind() {
        let directory = directory();
        let (misnamed, misnamed_socket) = left_by(&directory, MISNAMED_HOST);
        let (linked_manifest, linked) = gone_host(&directory);
        fs::remove_file(&linked).unwrap();
        symlink(directory.path().join(MISNAMED_HOST), &linked).unwrap();

        let _bound = bind_another(&directory);

        for kept in [misnamed, misnamed_socket, linked_manifest, linked] {
            assert!(present(&kept), "{}", kept.display());
        }
    }

    fn sockets_first(names: &mut [OsString]) {
        names.sort_by_key(|name| {
            (
                !name.to_string_lossy().ends_with(SOCKET_SUFFIX),
                name.clone(),
            )
        });
    }

    fn manifests_first(names: &mut [OsString]) {
        names.sort_by_key(|name| {
            (
                !name.to_string_lossy().ends_with(MANIFEST_SUFFIX),
                name.clone(),
            )
        });
    }

    /// Each host's two entries side by side, so the names one bind reads
    /// mention the fewest hosts.
    fn pairs(names: &mut [OsString]) {
        names.sort();
    }

    /// One bind leaves discovery complete past [`MAX_DIRECTORY_ENTRIES`]
    /// entries gone hosts left, whichever order the directory lists them
    /// in: the names it reads mention at least half that many hosts.
    #[test_case(sockets_first; "sockets_first")]
    #[test_case(manifests_first; "manifests_first")]
    #[test_case(pairs; "pairs")]
    fn many_hosts_gone_leave_discovery_complete_after_one_bind(order: fn(&mut [OsString])) {
        let directory = directory();
        let (_host, session) = live_host(&directory);
        for _ in 0..GONE_HOSTS {
            gone_host(&directory);
        }
        let mut names: Vec<OsString> = fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(names.len() > MAX_DIRECTORY_ENTRIES);
        order(&mut names);
        let opened = open(&directory);

        opened.prune_stale(
            &opened.verify().unwrap(),
            &token().unwrap(),
            names.into_iter(),
        );

        let peers = smol::block_on(discover(&opened)).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].session_id, session.session_id());
    }

    /// A host that takes connections and never answers, as a suspended one
    /// does, is skipped, and hosts are asked at once, so two of them cost
    /// one deadline.
    #[test]
    fn hosts_that_never_answer_are_skipped_within_one_deadline() {
        let directory = directory();
        let (_host, session) = live_host(&directory);
        let _hung: Vec<_> = (0..2)
            .map(|_| published_by(&directory, &token().unwrap()))
            .collect();
        let started = Instant::now();

        let peers = smol::block_on(discover(&open(&directory))).unwrap();

        assert!(started.elapsed() < IO_TIMEOUT * 2);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].session_id, session.session_id());
    }

    /// A session of `host` that only says what it does.
    fn shown_by(host: &str, session: SessionId) -> PeerInfo {
        PeerInfo {
            target: Route {
                host: host.to_owned(),
                session,
                generation: token().unwrap(),
            }
            .target(),
            session_id: session,
            name: String::new(),
            handle: None,
            cwd: PathBuf::new(),
            busy: false,
            blocked: false,
            inbound: InboundPolicy::Refuse,
            topics: Vec::new(),
            broadcasts: false,
            groups: Vec::new(),
            status: None,
            status_only: true,
        }
    }

    fn shown_sessions(host: &str, count: usize) -> Vec<PeerInfo> {
        (0..count)
            .map(|_| shown_by(host, SessionId::generate()))
            .collect()
    }

    /// A host named `host` that answers every list with what `listing`
    /// holds by then.
    fn listing_host(
        directory: &TempDir,
        host: &str,
        listing: Arc<Mutex<Vec<PeerInfo>>>,
    ) -> smol::Task<()> {
        let (_manifest, _socket, listener) = published_by(directory, host);
        let listener = Async::new(listener).unwrap();
        smol::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = read_frame::<Request>(&mut stream).await;
                let peers = lock(&listing).clone();
                let response = Response::Peers {
                    version: PROTOCOL_VERSION,
                    peers,
                };
                let _ = write_frame(&mut stream, &response).await;
            }
        })
    }

    fn shown_in(peers: &[PeerInfo]) -> BTreeSet<SessionId> {
        peers
            .iter()
            .filter(|peer| peer.status_only)
            .map(|peer| peer.session_id)
            .collect()
    }

    /// Sessions that only say what they do and a host may not list, one not
    /// its own, one past what a peer may list, one with no route, and those
    /// past its own cap, are skipped and leave messaging complete.
    #[test]
    fn a_host_listing_only_what_sessions_do_never_makes_discovery_partial() {
        let directory = directory();
        let (_host, session) = live_host(&directory);
        let name = token().unwrap();
        let mut listing = shown_sessions(&name, MAX_SESSIONS + PAST_A_HOSTS_CAP);
        listing[0].target = Route {
            host: token().unwrap(),
            session: listing[0].session_id,
            generation: token().unwrap(),
        }
        .target();
        listing[1].name = "x".repeat(MAX_LABEL_BYTES + 1);
        listing[2].target = MISNAMED_HOST.into();
        let valid: BTreeSet<SessionId> = listing[INVALID_LISTED..]
            .iter()
            .map(|peer| peer.session_id)
            .take(MAX_SESSIONS)
            .collect();
        let _listing = listing_host(&directory, &name, Arc::new(Mutex::new(listing)));

        let peers = smol::block_on(discover(&open(&directory))).unwrap();

        assert_eq!(
            peers
                .iter()
                .filter(|peer| !peer.status_only)
                .map(|peer| peer.session_id)
                .collect::<Vec<_>>(),
            [session.session_id()]
        );
        assert_eq!(shown_in(&peers), valid);
    }

    /// The cap cuts a host's sessions by id, whatever order it lists them
    /// in, so the same are kept run after run and as the host lists more.
    #[test]
    fn a_host_the_cap_cuts_through_keeps_its_first_sessions() {
        let directory = directory();
        let mut hosts: Vec<String> = (0..WHOLE_HOSTS + 1).map(|_| token().unwrap()).collect();
        hosts.sort();
        let cut = hosts.pop().unwrap();
        let mut kept = BTreeSet::new();
        let _whole: Vec<_> = hosts
            .iter()
            .map(|host| {
                let listing = shown_sessions(host, WHOLE_HOST_SESSIONS);
                kept.extend(listing.iter().map(|peer| peer.session_id));
                listing_host(&directory, host, Arc::new(Mutex::new(listing)))
            })
            .collect();
        let room = MAX_SHOWN_PEERS - kept.len();
        let mut listing = shown_sessions(&cut, CUT_HOST_SESSIONS);
        kept.extend(listing.iter().map(|peer| peer.session_id).take(room));
        listing.reverse();
        let listing = Arc::new(Mutex::new(listing));
        let _cut = listing_host(&directory, &cut, Arc::clone(&listing));
        let opened = open(&directory);

        let first = shown_in(&smol::block_on(discover(&opened)).unwrap());
        let again = shown_in(&smol::block_on(discover(&opened)).unwrap());
        lock(&listing).splice(0..0, shown_sessions(&cut, INSERTED_SESSIONS));
        let after_inserts = shown_in(&smol::block_on(discover(&opened)).unwrap());

        assert_eq!(first, kept);
        assert_eq!(again, kept);
        assert_eq!(after_inserts, kept);
    }

    #[test]
    fn direct_handshake_rejects_protocol_and_incarnation_mismatch() {
        smol::block_on(async {
            let directory = directory();
            let host =
                PeerHost::start_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0)))
                    .unwrap();
            let mut stream = host
                .0
                .endpoint
                .directory
                .connect(&host.0.incarnation)
                .await
                .unwrap();
            write_frame(
                &mut stream,
                &Request::List {
                    version: 0,
                    host: host.0.incarnation.clone(),
                },
            )
            .await
            .unwrap();
            assert!(matches!(
                read_frame::<Response>(&mut stream).await.unwrap(),
                Response::Error { .. }
            ));
            let mut stream = host
                .0
                .endpoint
                .directory
                .connect(&host.0.incarnation)
                .await
                .unwrap();
            write_frame(
                &mut stream,
                &Request::List {
                    version: super::PROTOCOL_VERSION,
                    host: token().unwrap(),
                },
            )
            .await
            .unwrap();
            assert!(matches!(
                read_frame::<Response>(&mut stream).await.unwrap(),
                Response::Error { .. }
            ));
        });
    }

    #[test]
    fn lost_response_is_unknown_and_named_retries_retain_identity() {
        smol::block_on(async {
            let directory = directory();
            let host =
                PeerHost::start_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0)))
                    .unwrap();
            let sender = host
                .register(PeerDescriptor {
                    session_id: SessionId::generate(),
                    name: "sender".into(),
                    cwd: directory.path().to_owned(),
                    mode: AgentMode::Build,
                    permission_mode: PermissionMode::Ask,
                    inbound: InboundPolicy::Auto,
                    blocked: false,
                    busy: false,
                })
                .unwrap();
            let id = token().unwrap();
            let (_endpoint, listener) = Endpoint::bind(open(&directory), &id).unwrap();
            let route = Route {
                host: id,
                session: SessionId::generate(),
                generation: token().unwrap(),
            };
            let target = lock(&sender.0.state).peer_name(&route.target()).unwrap();
            let (receipt, first_id) =
                future::zip(sender.send_named(&target, "text", None, "request"), async {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    match read_frame::<Request>(&mut stream).await.unwrap() {
                        Request::Send { delivery, .. } => delivery.message_id,
                        _ => panic!("expected delivery"),
                    }
                })
                .await;
            assert_eq!(receipt.unwrap().status, UNKNOWN);
            assert!(
                first_id
                    .strip_prefix("pmsg_")
                    .is_some_and(|words| valid_name(words, MESSAGE_WORDS))
            );
            let (receipt, retry_id) =
                future::zip(sender.send_named(&target, "text", None, "request"), async {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    match read_frame::<Request>(&mut stream).await.unwrap() {
                        Request::Send { delivery, .. } => delivery.message_id,
                        _ => panic!("expected retry"),
                    }
                })
                .await;
            assert_eq!(receipt.unwrap().status, UNKNOWN);
            assert_eq!(first_id, retry_id);
            let oversized = "\0".repeat(crate::peers::MAX_BODY_BYTES);
            assert_eq!(
                sender
                    .send_named(&target, &oversized, None, "oversized")
                    .await
                    .unwrap()
                    .status,
                REFUSED
            );
        });
    }

    /// A session, and a recipient it knows by a word target whose host the
    /// test answers for.
    fn fake_recipient(directory: &TempDir) -> (PeerSession, Endpoint, Async<UnixListener>, String) {
        let host =
            PeerHost::start_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0))).unwrap();
        let sender = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        let id = token().unwrap();
        let (endpoint, listener) = Endpoint::bind(open(directory), &id).unwrap();
        let route = Route {
            host: id,
            session: SessionId::generate(),
            generation: token().unwrap(),
        };
        let target = lock(&sender.0.state).peer_name(&route.target()).unwrap();
        (sender, endpoint, listener, target)
    }

    /// Answers the next send on `listener` as `answer` says.
    async fn answer(listener: &Async<UnixListener>, answer: Answer) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut length = [0_u8; 4];
        stream.read_exact(&mut length).await.unwrap();
        let mut frame = vec![0; u32::from_be_bytes(length) as usize];
        stream.read_exact(&mut frame).await.unwrap();
        let Request::Send { delivery, .. } = serde_json::from_slice::<Request>(&frame).unwrap()
        else {
            panic!("expected a delivery");
        };
        let (status, message_id) = match answer {
            Answer::Status(status) => (status, delivery.message_id),
            Answer::Mismatched => (STATUS_QUEUED, token().unwrap()),
            Answer::Older => match serde_json::from_slice::<OlderRequest>(&frame) {
                Ok(older) => {
                    assert_eq!(serde_json::to_vec(&older).unwrap(), frame);
                    (STATUS_QUEUED, delivery.message_id)
                }
                Err(_) => return,
            },
        };
        let receipt = SendReceipt::new(status, &message_id, None);
        write_frame(&mut stream, &Response::Receipt { receipt })
            .await
            .unwrap();
    }

    #[test_case(SendOrigin::Session, Ok(STATUS_QUEUED); "ordinary_traffic")]
    #[test_case(SendOrigin::Automation(AUTOMATION.into()), Err(OLDER_RECIPIENT); "marked_traffic")]
    fn older_peers_read_ordinary_traffic_unchanged_and_refuse_the_marker(
        origin: SendOrigin,
        expected: Result<&str, &str>,
    ) {
        smol::block_on(async {
            let directory = directory();
            let (sender, _endpoint, listener, target) = fake_recipient(&directory);
            let (sent, ()) = future::zip(
                sender.send_from(&origin, &target, TEXT, None, REQUEST_ID),
                answer(&listener, Answer::Older),
            )
            .await;
            assert_eq!(
                sent.map(|receipt| receipt.status)
                    .map_err(|failure| (failure.kind, failure.reason)),
                expected
                    .map(str::to_owned)
                    .map_err(|reason| (SendFailureKind::Refused, reason.to_owned()))
            );
        });
    }

    #[test_case(Answer::Status(STATUS_QUEUED), Ok(STATUS_QUEUED); "queued")]
    #[test_case(Answer::Status(STATUS_HELD), Ok(STATUS_HELD); "held")]
    #[test_case(Answer::Mismatched, Ok(STATUS_UNKNOWN); "unknown")]
    #[test_case(Answer::Status(STATUS_REFUSED), Err(SendFailureKind::Refused); "refused")]
    #[test_case(Answer::Status(STATUS_RATE_LIMITED), Err(SendFailureKind::RateLimited); "rate_limited")]
    fn automation_sends_report_what_the_recipient_answered(
        given: Answer,
        expected: Result<&str, SendFailureKind>,
    ) {
        smol::block_on(async {
            let directory = directory();
            let (sender, _endpoint, listener, target) = fake_recipient(&directory);
            let origin = SendOrigin::Automation(AUTOMATION.into());
            let (sent, ()) = future::zip(
                sender.send_from(&origin, &target, TEXT, None, REQUEST_ID),
                answer(&listener, given),
            )
            .await;
            assert_eq!(
                sent.map(|receipt| receipt.status)
                    .map_err(|failure| failure.kind),
                expected.map(str::to_owned)
            );
        });
    }
}
