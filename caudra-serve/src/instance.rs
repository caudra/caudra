use std::fmt;
use std::fs;
#[cfg(unix)]
use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::mem;
#[cfg(unix)]
use std::mem::offset_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use caudra_docs::DocsLibrary;
use caudra_integrations::default_transport;
#[cfg(unix)]
use caudra_storage::node_lock_held;
use caudra_storage::serve_record::{
    SERVE_RECORD_FILE, ServeRecordError, read_serve_record, serve_record_path,
};
use caudra_storage::{
    ServeLock, StateDir, StorageError, atomic_write_permissions, serve_lock_held, try_serve_lock,
};
#[cfg(unix)]
use rustix::fs::{AtFlags, FileType, statat, unlinkat};
#[cfg(unix)]
use rustix::io::Errno;
#[cfg(unix)]
use rustix::process::geteuid;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::acp_socket::SOCKET_LIMITS;
use crate::auth::{PairingId, Secret};
use crate::client::{Client, Endpoint};
use crate::interfaces::PairChoice;
use crate::{
    Access, AcpConnector, Projects, SERVE_LIMITS, ServeError, Server, StatusFeed, VERSION,
};

pub const RECORD_FILE: &str = SERVE_RECORD_FILE;
pub(crate) const RECORD_MODE: u32 = 0o600;
/// Holds what the server keeps besides its record: its socket and the
/// signed-in devices.
pub(crate) const SERVE_DIRECTORY: &str = "serve";
#[cfg(unix)]
pub const SOCKET_DIRECTORY: &str = SERVE_DIRECTORY;
#[cfg(unix)]
const SOCKET_DIRECTORY_MODE: u32 = 0o700;
#[cfg(unix)]
pub const SOCKET_FILE: &str = "socket";
/// The longest path `bind` takes: the size of `sun_path` less its closing NUL.
#[cfg(unix)]
const MAX_SOCKET_PATH: usize =
    size_of::<libc::sockaddr_un>() - offset_of!(libc::sockaddr_un, sun_path) - 1;
#[cfg(unix)]
pub(crate) const OTHERS_ACCESS: u32 = 0o077;
#[cfg(unix)]
const OTHERS_WRITE: u32 = 0o022;
#[cfg(unix)]
pub(crate) const MODE_BITS: u32 = 0o777;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Every attempt after the first starts with at least this long left, so the
/// deadline never cuts short a request that a live server would answer and
/// turns its answer into a timeout.
const LEAST_ATTEMPT: Duration = Duration::from_millis(50);
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
pub const HTTP_SCHEME: &str = "http://";
const NOT_SERVER_URL: &str = "is not an http:// URL of an IP address and port";
const SERVE_PROCESS: &str = "caudra serve";
#[cfg(unix)]
const NODE_PROCESS: &str = "caudra node";

/// How many serve claims this process holds: a process that holds one is `caudra serve`.
static CLAIMS: AtomicUsize = AtomicUsize::new(0);

/// Where a browser on this machine reaches a server: plain HTTP on an IP
/// address and port, the only kind a client trusts `serve.json` to name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerUrl(SocketAddr);

/// A server that listens on every address is reached on loopback.
impl From<SocketAddr> for ServerUrl {
    fn from(mut addr: SocketAddr) -> Self {
        match addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => addr.set_ip(Ipv4Addr::LOCALHOST.into()),
            IpAddr::V6(ip) if ip.is_unspecified() => addr.set_ip(Ipv6Addr::LOCALHOST.into()),
            _ => {}
        }
        Self(addr)
    }
}

impl TryFrom<String> for ServerUrl {
    type Error = String;

    fn try_from(url: String) -> Result<Self, Self::Error> {
        url.strip_prefix(HTTP_SCHEME)
            .and_then(|authority| authority.parse::<SocketAddr>().ok())
            .filter(|addr| !addr.ip().is_unspecified() && !addr.ip().is_multicast())
            .map(Self)
            .ok_or_else(|| format!("{url} {NOT_SERVER_URL}"))
    }
}

impl ServerUrl {
    #[cfg(any(windows, test))]
    pub(crate) fn addr(&self) -> SocketAddr {
        self.0
    }
}

impl From<ServerUrl> for String {
    fn from(url: ServerUrl) -> Self {
        url.to_string()
    }
}

impl fmt::Display for ServerUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{HTTP_SCHEME}{}", self.0)
    }
}

/// Where the server of a state directory listens, for a client that wants to
/// reach it. Holding the serve lock decides which process is the server. On
/// Unix the command line reaches it over `socket`, which no other user can
/// connect to, and browsers over `url`. On Windows both use `url`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServeRecord {
    pub pid: u32,
    pub version: String,
    pub(crate) url: ServerUrl,
    #[cfg(unix)]
    pub(crate) socket: PathBuf,
    pub(crate) secret: Secret,
}

impl Endpoint for ServeRecord {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn secret(&self) -> &Secret {
        &self.secret
    }

    #[cfg(unix)]
    fn socket(&self) -> &Path {
        &self.socket
    }

    #[cfg(windows)]
    fn url(&self) -> &ServerUrl {
        &self.url
    }
}

/// A server that answered as the process its record names, and the sign-in
/// link it minted while answering, on this machine and on each address
/// another device may reach it at.
#[derive(Debug)]
pub struct Running {
    pub record: ServeRecord,
    pub login_url: String,
    /// The likeliest first, and loopback last.
    pub pair_links: Vec<PairChoice>,
    /// Whether it listens on an address besides loopback, which another
    /// device may reach once it has one.
    pub listens_beyond_loopback: bool,
    /// What stands in for the `caudra connect` link while its browser
    /// address waits for its certificate.
    pub connect_waiting: Option<String>,
    /// What tells what becomes of the code in the links, `None` from a
    /// server too old to say.
    pub pairing: Option<PairingId>,
}

/// What a `caudra serve` finds when it asks to serve its state directory.
#[derive(Debug)]
pub enum Claim {
    Won(Instance),
    Running(Running),
}

/// This process's claim to serve its state directory, held until drop. The
/// drop withdraws the record it published while the record still names this
/// process, and the socket.
#[derive(Debug)]
pub struct Instance {
    _lock: ServeLock,
    state_dir: StateDir,
    record_path: PathBuf,
    #[cfg(unix)]
    socket_directory: PathBuf,
    /// The only socket this instance removes.
    #[cfg(unix)]
    bound: Option<PrivateSocket>,
}

impl Instance {
    /// Reads the published record and checks the answering server, without taking its lock or minting a credential.
    pub fn probe(
        state_dir: &StateDir,
        budget: Duration,
    ) -> Result<Option<ServeRecord>, ServeError> {
        let Some(record) = read_record(&record_path(state_dir))? else {
            return Ok(None);
        };
        match Client::new()?.ping(&record, REQUEST_TIMEOUT.min(budget)) {
            Ok(()) => Ok(Some(record)),
            Err(ServeError::Unreachable { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn pairing(state_dir: &StateDir, budget: Duration) -> Result<Option<Running>, ServeError> {
        read_record(&record_path(state_dir))?
            .map(|record| confirm(&Client::new()?, record, budget))
            .transpose()
    }
    /// Serves `state_dir`, or finds the server that does. A record can name a
    /// server that died and left it, or one that stopped listening and is
    /// about to let go, so a server that does not answer, or refuses the
    /// record's secret, is asked again until `budget` runs out.
    pub fn claim(state_dir: &StateDir, budget: Duration) -> Result<Claim, ServeError> {
        let path = record_path(state_dir);
        let client = Client::new()?;
        let mut last_miss = None;
        let claim = poll(Instant::now() + budget, |remaining| {
            if let Some(instance) = Self::try_claim(state_dir)? {
                return Ok(Some(Claim::Won(instance)));
            }
            let Some(record) = read_record(&path)? else {
                last_miss = None;
                return Ok(None);
            };
            match confirm(&client, record, remaining) {
                Ok(running) => Ok(Some(Claim::Running(running))),
                Err(miss @ (ServeError::Unreachable { .. } | ServeError::Refused { .. })) => {
                    last_miss = Some(miss);
                    Ok(None)
                }
                Err(error) => Err(error),
            }
        })?;
        claim.ok_or_else(|| last_miss.unwrap_or(ServeError::Unpublished { path, budget }))
    }

    /// Stops the server `running` names, or lets it finish a stop it began
    /// since the claim, and serves `state_dir` in its place once it lets go,
    /// waiting up to `budget`.
    pub fn replace(
        state_dir: &StateDir,
        running: &ServeRecord,
        budget: Duration,
    ) -> Result<Self, ServeError> {
        let deadline = Instant::now() + budget;
        match Client::new()?.shutdown(running, REQUEST_TIMEOUT.min(budget)) {
            Ok(()) | Err(ServeError::Unreachable { .. }) => {}
            Err(error) => return Err(error),
        }
        poll(deadline, |_| Self::try_claim(state_dir))?.ok_or(ServeError::StillServing {
            pid: running.pid,
            budget,
        })
    }

    /// Asks the server `running` names to restart in place, and waits up to
    /// `budget` for the restarted one, which publishes a fresh secret.
    pub fn restart(
        state_dir: &StateDir,
        running: &ServeRecord,
        budget: Duration,
    ) -> Result<ServeRecord, ServeError> {
        Self::request_restart(state_dir, running, budget, false)
    }

    /// Like [`Self::restart`], consenting to migration for this restart.
    pub fn restart_with_migration(
        state_dir: &StateDir,
        running: &ServeRecord,
        budget: Duration,
    ) -> Result<ServeRecord, ServeError> {
        Self::request_restart(state_dir, running, budget, true)
    }

    fn request_restart(
        state_dir: &StateDir,
        running: &ServeRecord,
        budget: Duration,
        migrate: bool,
    ) -> Result<ServeRecord, ServeError> {
        let deadline = Instant::now() + budget;
        let client = Client::new()?;
        // The server checks for migrations before answering the POST.
        client.restart(running, migrate, budget)?;
        let path = record_path(state_dir);
        poll(deadline, |remaining| {
            let Some(record) = read_record(&path)? else {
                return Ok(None);
            };
            if record.secret.is(&running.secret) {
                return Ok(None);
            }
            match client.ping(&record, REQUEST_TIMEOUT.min(remaining)) {
                Ok(()) => Ok(Some(record)),
                Err(ServeError::Unreachable { .. }) => Ok(None),
                Err(error) => Err(error),
            }
        })?
        .ok_or(ServeError::NotBack {
            pid: running.pid,
            budget,
        })
    }

    /// Listens on `addr` and publishes where. The server withdraws the record
    /// before it stops listening, so the record never names a port another
    /// process could take, and lets go of the claim once it has stopped.
    pub fn serve(
        self,
        addr: SocketAddr,
        access: Access,
        acp: Arc<dyn AcpConnector>,
        projects: Projects,
        status: StatusFeed,
        docs: DocsLibrary,
    ) -> Result<Server, ServeError> {
        let state_dir = self.state_dir.clone();
        Server::start(
            addr,
            state_dir,
            Some(self),
            SERVE_LIMITS,
            SOCKET_LIMITS,
            access,
            acp,
            projects,
            status,
            docs,
            default_transport(),
        )
    }

    /// A record left while nobody holds the lock is from a server that died,
    /// so it goes before a client can read it. Nothing in the state directory
    /// is touched until it is known that no other user may write there.
    fn try_claim(state_dir: &StateDir) -> Result<Option<Self>, ServeError> {
        #[cfg(unix)]
        ensure_state_dir_private(state_dir.persistent_path())?;
        let Some(lock) = try_serve_lock(state_dir)? else {
            return Ok(None);
        };
        let instance = Self {
            _lock: lock,
            state_dir: state_dir.clone(),
            record_path: record_path(state_dir),
            #[cfg(unix)]
            socket_directory: socket_directory(state_dir),
            #[cfg(unix)]
            bound: None,
        };
        CLAIMS.fetch_add(1, Ordering::Relaxed);
        remove_if_present(&instance.record_path)?;
        Ok(Some(instance))
    }

    /// Binds the socket the command line reaches this server over, as
    /// [`PrivateSocket::bind`] does. Nothing names it until
    /// [`Self::publish`].
    #[cfg(unix)]
    pub(crate) fn listen(&mut self) -> Result<UnixListener, ServeError> {
        let (socket, listener) = PrivateSocket::bind(&self.socket_directory)?;
        self.bound = Some(socket);
        Ok(listener)
    }

    #[cfg(unix)]
    fn socket_path(&self) -> PathBuf {
        self.socket_directory.join(SOCKET_FILE)
    }

    pub(crate) fn publish(&self, url: &ServerUrl, secret: &Secret) -> Result<(), ServeError> {
        let record = ServeRecord {
            pid: process::id(),
            version: VERSION.to_owned(),
            url: url.clone(),
            #[cfg(unix)]
            socket: self.socket_path(),
            secret: secret.clone(),
        };
        let json = serde_json::to_vec(&record).map_err(|source| ServeError::Record {
            path: self.record_path.clone(),
            source,
        })?;
        atomic_write_permissions(&self.record_path, &json, RECORD_MODE)?;
        Ok(())
    }

    /// Keeps the lock for as long as the process lives, for a stop that left
    /// sessions running: no server may start beside them, and the OS lets go
    /// of the lock once the process, every thread in it, is gone.
    pub(crate) fn hold_until_exit(self) {
        mem::forget(self);
    }

    pub(crate) fn withdraw(&self) {
        if let Err(error) = remove_own_record::<ServeRecord>(&self.record_path) {
            tracing::warn!(path = %self.record_path.display(), %error, "serve record left in place");
        }
        #[cfg(unix)]
        if let Some(socket) = &self.bound {
            socket.remove();
        }
    }
}

/// A socket bound in a directory only this user may enter, by the process
/// that removes it.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct PrivateSocket {
    directory: File,
    path: PathBuf,
}

#[cfg(unix)]
impl PrivateSocket {
    /// Binds [`SOCKET_FILE`] in `directory`, which it creates or checks as
    /// [`open_private_directory`] does, in place of a socket of this user's
    /// that a process that died left there. The umask sets the socket's own
    /// mode, so that directory is what keeps other users from connecting,
    /// from the moment the socket exists.
    pub(crate) fn bind(directory: &Path) -> Result<(Self, UnixListener), ServeError> {
        let path = directory.join(SOCKET_FILE);
        if path.as_os_str().len() > MAX_SOCKET_PATH {
            return Err(ServeError::SocketPathTooLong {
                path,
                max: MAX_SOCKET_PATH,
            });
        }
        let directory = open_private_directory(directory)?;
        remove_own_socket(&directory, &path)?;
        let listener = UnixListener::bind(&path).map_err(|source| ServeError::BindSocket {
            path: path.clone(),
            source,
        })?;
        listener.set_nonblocking(true)?;
        Ok((Self { directory, path }, listener))
    }

    pub(crate) fn remove(&self) {
        if let Err(error) = remove_own_socket(&self.directory, &self.path) {
            tracing::warn!(path = %self.path.display(), %error, "socket left in place");
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.withdraw();
        CLAIMS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) fn record_path(state_dir: &StateDir) -> PathBuf {
    serve_record_path(state_dir)
}

#[cfg(unix)]
fn socket_directory(state_dir: &StateDir) -> PathBuf {
    state_dir.persistent_path().join(SOCKET_DIRECTORY)
}

/// Whoever may write to the state directory may replace what the server
/// keeps there, so it must be this user's and closed to other writers.
#[cfg(unix)]
pub(crate) fn ensure_state_dir_private(path: &Path) -> Result<(), ServeError> {
    let metadata = fs::metadata(path)?;
    let uid = metadata.uid();
    if uid != geteuid().as_raw() {
        return Err(ServeError::StateDirNotYours {
            path: path.to_owned(),
            uid,
        });
    }
    let mode = metadata.mode() & MODE_BITS;
    if mode & OTHERS_WRITE != 0 {
        return Err(ServeError::StateDirNotPrivate {
            path: path.to_owned(),
            mode,
        });
    }
    Ok(())
}

/// Opens the directory of the socket and the devices, creating it when
/// missing, and refuses a link or a directory another user may enter.
/// Removals are named relative to the directory opened, so nothing put at
/// `path` later redirects one.
#[cfg(unix)]
pub(crate) fn open_private_directory(path: &Path) -> Result<File, ServeError> {
    let failed = |source| ServeError::BindSocket {
        path: path.to_owned(),
        source,
    };
    let in_the_way = || ServeError::SocketInTheWay {
        path: path.to_owned(),
    };
    match DirBuilder::new().mode(SOCKET_DIRECTORY_MODE).create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(failed(error)),
        _ => {}
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR) => in_the_way(),
            _ => failed(error),
        })?;
    let metadata = directory.metadata().map_err(failed)?;
    if metadata.uid() != geteuid().as_raw() || metadata.mode() & OTHERS_ACCESS != 0 {
        return Err(in_the_way());
    }
    Ok(directory)
}

/// Removes only a socket this user bound in `directory`, so a server that
/// died leaves nothing behind that keeps the next one from binding, and
/// anything else at `path` stays.
#[cfg(unix)]
fn remove_own_socket(directory: &File, path: &Path) -> Result<(), ServeError> {
    let failed = |errno: Errno| ServeError::BindSocket {
        path: path.to_owned(),
        source: errno.into(),
    };
    let entry = match statat(directory, SOCKET_FILE, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(entry) => entry,
        Err(Errno::NOENT) => return Ok(()),
        Err(errno) => return Err(failed(errno)),
    };
    if FileType::from_raw_mode(entry.st_mode) != FileType::Socket
        || entry.st_uid != geteuid().as_raw()
    {
        return Err(ServeError::SocketInTheWay {
            path: path.to_owned(),
        });
    }
    match unlinkat(directory, SOCKET_FILE, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(errno) => Err(failed(errno)),
    }
}

/// Asks the server `record` names for a login code, which only a server that
/// holds the record's secret mints, and checks that it is the process the
/// record names.
fn confirm(
    client: &Client,
    record: ServeRecord,
    remaining: Duration,
) -> Result<Running, ServeError> {
    let reply = client.login_code(&record, REQUEST_TIMEOUT.min(remaining))?;
    if reply.pid != record.pid {
        return Err(ServeError::Impostor {
            recorded: record.pid,
            answered: reply.pid,
        });
    }
    Ok(Running {
        login_url: reply.code.login_url(&record.url),
        pair_links: reply
            .code
            .pair_choices(&reply.interfaces, reply.connect.as_ref()),
        listens_beyond_loopback: reply.listens_beyond_loopback,
        connect_waiting: reply
            .connect
            .filter(|connect| !connect.certified)
            .map(|connect| connect.waiting_line()),
        pairing: reply.pairing,
        record,
    })
}

pub(crate) fn read_record(path: &Path) -> Result<Option<ServeRecord>, ServeError> {
    read_private_record(path)
}

/// The record at `path`, read as [`read_serve_record`] does.
pub(crate) fn read_private_record<R: DeserializeOwned>(
    path: &Path,
) -> Result<Option<R>, ServeError> {
    read_serve_record(path).map_err(|error| match error {
        ServeRecordError::Json { path, source } => ServeError::Record { path, source },
        ServeRecordError::NotYours { path, uid } => ServeError::RecordNotYours { path, uid },
        ServeRecordError::NotPrivate { path, mode } => ServeError::RecordNotPrivate { path, mode },
        ServeRecordError::NotFile { path } => ServeError::RecordNotFile { path },
        ServeRecordError::Io(error) => error.into(),
    })
}

/// The process that runs the browsers and computers of a state directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServiceHost {
    Here,
    Serve,
    #[cfg(unix)]
    Node,
}

/// Which process runs the browsers and computers of `state_dir` now: its `caudra serve`, else
/// its `caudra node` unless this process is that node (`node_here`), else this process. A
/// process that holds a serve claim is that server, and answers without touching the disk.
pub(crate) fn service_host(
    state_dir: &StateDir,
    #[cfg_attr(not(unix), expect(unused_variables))] node_here: bool,
) -> ServiceHost {
    if serves_here() {
        return ServiceHost::Here;
    }
    if held(serve_lock_held(state_dir), SERVE_PROCESS) {
        return ServiceHost::Serve;
    }
    #[cfg(unix)]
    if !node_here && held(node_lock_held(state_dir), NODE_PROCESS) {
        return ServiceHost::Node;
    }
    ServiceHost::Here
}

fn held(probed: Result<bool, StorageError>, process: &str) -> bool {
    probed.unwrap_or_else(|error| {
        tracing::debug!(%error, process, "could not tell whether the process runs");
        false
    })
}

/// Whether this process holds a serve claim.
pub(crate) fn serves_here() -> bool {
    CLAIMS.load(Ordering::Relaxed) > 0
}

/// Removes the record at `path` while it names this process.
pub(crate) fn remove_own_record<R: Endpoint + DeserializeOwned>(
    path: &Path,
) -> Result<(), ServeError> {
    if read_private_record::<R>(path)?.is_some_and(|record| record.pid() == process::id()) {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(crate) fn remove_if_present(path: &Path) -> Result<(), ServeError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Calls `attempt` with the time left until `deadline` until it finds
/// something or too little time is left for another try. It runs at least
/// once.
pub(crate) fn poll<T>(
    deadline: Instant,
    mut attempt: impl FnMut(Duration) -> Result<Option<T>, ServeError>,
) -> Result<Option<T>, ServeError> {
    loop {
        if let Some(found) = attempt(deadline.saturating_duration_since(Instant::now()))? {
            return Ok(Some(found));
        }
        let Some(spare) = deadline
            .saturating_duration_since(Instant::now())
            .checked_sub(LEAST_ATTEMPT)
        else {
            return Ok(None);
        };
        thread::sleep(POLL_INTERVAL.min(spare));
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::ffi::CString;
    use std::net::{IpAddr, Ipv4Addr, TcpStream};
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    #[cfg(unix)]
    use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender};

    use caudra_agent::peers::ReleaseWhen;
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::OpenSession;
    use caudra_storage::try_node_lock;
    #[cfg(unix)]
    use caudra_terminal_host::bounded_process::{ProcessError, ProcessGroups, run_apart};
    use http::StatusCode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    #[cfg(unix)]
    use crate::Limits;
    use crate::acp_socket::SocketLimits;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use crate::take_over::TakeOverRefusal;
    use crate::take_over::{NOT_SERVING, move_to_server};
    use crate::test_server::{
        answer_always, answer_once, closed, docs, echo, no_status, offline, projects_of, raw_reply,
    };
    use crate::{
        AcpConnector, AcpInput, AcpOutput, AcpStopError, HostClaim, HostSessions, IdleClose,
        LOGIN_FRAGMENT, Restarts,
    };

    const ANY_PORT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    const SHORT_BUDGET: Duration = Duration::from_millis(200);
    const LONG_BUDGET: Duration = Duration::from_secs(30);
    const NEVER_ASKED: &str = "the claimant never asked the recorded server";
    const TOOK_THE_REPLY: &str = "the client took a reply it should have refused";
    const ALREADY_SERVED: &str = "the state directory was served already";
    const SECOND_CLAIMANT_WON: &str = "a second claimant won while the first held the lock";
    const NOT_WHAT_THE_SUCCESSOR_LEFT: &str = "the claim ended other than the successor left it";
    const SESSIONS_STILL_STOPPING: &str = "a claimant won while the sessions were still stopping";
    const SESSIONS_LEFT_RUNNING: &str = "a claimant won while sessions that did not stop ran on";
    const STOP_HUNG: &str = "the server's stop never ended";
    const STOP_REFUSED: &str = "a session would not stop";
    #[cfg(unix)]
    const GIT_LEFT_RUNNING: &str = "a claimant won while worktree git the kill left ran on";
    /// Only on Unix does a node publish the socket its browsers answer on.
    #[cfg(unix)]
    const BESIDE_A_NODE: ServiceHost = ServiceHost::Node;
    #[cfg(not(unix))]
    const BESIDE_A_NODE: ServiceHost = ServiceHost::Here;
    #[cfg(unix)]
    const NOTHING_LEFT: &str = "the timed-out command was no longer tracked";
    #[cfg(unix)]
    const SLEEP: &str = "sleep";
    #[cfg(unix)]
    const LONGER_THAN_THE_TEST: &str = "3600";
    #[cfg(unix)]
    const GIT_TIMEOUT: Duration = Duration::from_millis(200);
    /// How long the git may take to start, or to end once killed.
    #[cfg(unix)]
    const GIT_TRACKED_WITHIN: Duration = Duration::from_secs(5);
    #[cfg(unix)]
    const NEVER_SETTLED: &str = "the git left running never ended once kills worked again";
    /// Long enough for a stop that returns at once, far too short for one
    /// that waits to be let finish.
    const TINY_DEADLINE: Duration = Duration::from_millis(50);
    const UNAUTHORIZED: &str = "401 Unauthorized";
    const REDIRECT: &str = "307 Temporary Redirect\r\nlocation: http://127.0.0.1:1/api/login-code";
    const JSON_OK: &str = "200 OK\r\ncontent-type: application/json";
    const OTHER_PROCESS_CODE: &str =
        r#"{"pid":4294967295,"code":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#;
    const ESCAPE_SEQUENCE_CODE: &str = r#"{"pid":1,"code":"\u001b[2JOpen http://evil.example"}"#;
    const SHORT_CODE: &str = r#"{"pid":1,"code":"AAAA"}"#;
    const OTHER_ALPHABET_CODE: &str =
        r#"{"pid":1,"code":"+/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#;
    #[cfg(unix)]
    const READABLE_BY_OTHERS: u32 = 0o644;
    #[cfg(unix)]
    const REAL_HOME: &str = "var-home";
    #[cfg(unix)]
    const LINKED_HOME: &str = "home";
    #[cfg(unix)]
    const STATE_DIRECTORY: &str = "state";
    /// Longer than any claim budget here, so only the socket can answer a
    /// claimant while these connections hold every port slot.
    #[cfg(unix)]
    const HELD_FOR: Duration = Duration::from_secs(3600);
    #[cfg(unix)]
    const PORT_SLOTS: u32 = 2;
    #[cfg(unix)]
    const FIFO_MODE: libc::mode_t = 0o600;
    #[cfg(unix)]
    const PRIVATE_MODE: u32 = 0o700;
    #[cfg(unix)]
    const OTHERS_MAY_ENTER: u32 = 0o755;
    #[cfg(unix)]
    const GROUP_MAY_WRITE: u32 = 0o775;
    #[cfg(unix)]
    const ANYONE_MAY_WRITE: u32 = 0o777;
    #[cfg(unix)]
    const ELSEWHERE: &str = "elsewhere";
    #[cfg(unix)]
    const LONG_NAME_PART: &str = "s";
    #[cfg(unix)]
    const OWNER_MAY_ONLY_LIST: u32 = 0o400;
    #[cfg(unix)]
    const SERVED_ANYWAY: &str = "served although something stood in the way";

    #[cfg(unix)]
    enum InTheWay {
        File,
        Directory,
        LinkToASocket,
        OpenSocketDirectory,
        FileForSocketDirectory,
        LinkedSocketDirectory,
        LinkedDirectoryOfALiveSocket,
    }

    enum Successor {
        Publishes,
        LetsGo,
    }

    #[cfg(unix)]
    enum NotAFile {
        Directory,
        Fifo,
    }

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        #[cfg(unix)]
        set_mode(temp.path(), PRIVATE_MODE);
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, state_dir)
    }

    fn write_record(state_dir: &StateDir, record: &ServeRecord) {
        atomic_write_permissions(
            &record_path(state_dir),
            &serde_json::to_vec(record).unwrap(),
            RECORD_MODE,
        )
        .unwrap();
    }

    fn won(state_dir: &StateDir) -> Instance {
        match Instance::claim(state_dir, SHORT_BUDGET).unwrap() {
            Claim::Won(instance) => instance,
            Claim::Running(running) => panic!("{ALREADY_SERVED}: {running:?}"),
        }
    }

    fn running(state_dir: &StateDir) -> Running {
        match Instance::claim(state_dir, LONG_BUDGET).unwrap() {
            Claim::Running(running) => running,
            Claim::Won(_) => panic!("{SECOND_CLAIMANT_WON}"),
        }
    }

    fn recorded(state_dir: &StateDir) -> Option<ServeRecord> {
        read_record(&record_path(state_dir)).unwrap()
    }

    #[cfg(unix)]
    fn socket_path(state_dir: &StateDir) -> PathBuf {
        socket_directory(state_dir).join(SOCKET_FILE)
    }

    #[cfg(unix)]
    fn private_directory(path: &Path) {
        DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_MODE)
            .create(path)
            .unwrap();
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    fn entry(path: &Path) -> Option<(fs::FileType, u32)> {
        fs::symlink_metadata(path)
            .ok()
            .map(|metadata| (metadata.file_type(), metadata.mode() & MODE_BITS))
    }

    enum Serving {
        Nobody,
        DeadServer,
        ThisProcess,
        AnotherProcess,
    }

    enum NodeRuns {
        Nowhere,
        InAnotherProcess,
        InThisProcess,
    }

    /// The browser host of a state directory as `serving` and `node` describe it.
    fn host_beside(serving: Serving, node: NodeRuns) -> ServiceHost {
        let (_temp, state_dir) = state_dir();
        if matches!(serving, Serving::DeadServer) {
            write_record(&state_dir, &closed().record(process::id().wrapping_add(1)));
        }
        let _claim = matches!(serving, Serving::ThisProcess).then(|| won(&state_dir));
        let _other = matches!(serving, Serving::AnotherProcess)
            .then(|| try_serve_lock(&state_dir).unwrap().unwrap());
        let _node = (!matches!(node, NodeRuns::Nowhere))
            .then(|| try_node_lock(&state_dir).unwrap().unwrap());

        service_host(&state_dir, matches!(node, NodeRuns::InThisProcess))
    }

    #[test_case(Serving::Nobody => ServiceHost::Here; "no_server")]
    #[test_case(Serving::DeadServer => ServiceHost::Here; "a_record_a_dead_server_left")]
    #[test_case(Serving::ThisProcess => ServiceHost::Here; "this_process")]
    #[test_case(Serving::AnotherProcess => ServiceHost::Serve; "another_process")]
    fn only_another_live_server_runs_the_browsers_elsewhere(serving: Serving) -> ServiceHost {
        host_beside(serving, NodeRuns::Nowhere)
    }

    #[test_case(Serving::Nobody, NodeRuns::InAnotherProcess => BESIDE_A_NODE; "a_node_beside")]
    #[test_case(Serving::Nobody, NodeRuns::InThisProcess => ServiceHost::Here; "the_node_itself")]
    #[test_case(Serving::AnotherProcess, NodeRuns::InAnotherProcess => ServiceHost::Serve; "a_server_and_a_node_beside")]
    #[test_case(Serving::AnotherProcess, NodeRuns::InThisProcess => ServiceHost::Serve; "the_node_beside_a_server")]
    #[test_case(Serving::ThisProcess, NodeRuns::InAnotherProcess => ServiceHost::Here; "the_server_beside_a_node")]
    #[test_case(Serving::DeadServer, NodeRuns::Nowhere => ServiceHost::Here; "no_node")]
    fn a_node_runs_the_browsers_only_where_no_server_runs(
        serving: Serving,
        node: NodeRuns,
    ) -> ServiceHost {
        host_beside(serving, node)
    }

    #[test_case(false; "absent")]
    #[test_case(true; "running")]
    fn probe_reads_the_record_without_claiming_the_state_directory(start: bool) {
        let (temp, state_dir) = state_dir();
        let server = start.then(|| {
            won(&state_dir)
                .serve(
                    ANY_PORT,
                    Access::default(),
                    echo(),
                    projects_of(&state_dir),
                    no_status(),
                    docs,
                )
                .unwrap()
        });
        let record = Instance::probe(&state_dir, SHORT_BUDGET).unwrap();
        assert_eq!(record.map(|record| record.pid), start.then(process::id));
        if let Some(server) = server {
            server.stop().unwrap();
        } else {
            assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn second_claimant_gets_a_login_link_from_the_holder() {
        let (_temp, state_dir) = state_dir();
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();

        let running = running(&state_dir);

        assert_eq!(running.record.pid, process::id());
        assert_eq!(&running.record.url, server.url());
        let link_prefix = format!("{}{LOGIN_FRAGMENT}", server.url());
        assert!(running.login_url.starts_with(&link_prefix), "{running:?}");
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(record_path(&state_dir))
                .unwrap()
                .permissions()
                .mode()
                & MODE_BITS,
            RECORD_MODE
        );
    }

    #[cfg(unix)]
    #[test]
    fn second_claimant_is_answered_while_browsers_hold_every_port_slot() {
        let (_temp, state_dir) = state_dir();
        let limits = Limits {
            lifetime: HELD_FOR,
            connections: PORT_SLOTS,
        };
        let server = Server::start(
            ANY_PORT,
            state_dir.clone(),
            Some(won(&state_dir)),
            limits,
            SOCKET_LIMITS,
            Access::default(),
            echo(),
            projects_of(&state_dir),
            no_status(),
            docs,
            offline(),
        )
        .unwrap();
        let _held: Vec<TcpStream> = (0..=PORT_SLOTS)
            .map(|_| TcpStream::connect(server.url().addr()).unwrap())
            .collect();

        assert_eq!(running(&state_dir).record.pid, process::id());
    }

    #[cfg(unix)]
    #[test]
    fn socket_sits_where_only_its_owner_may_enter() {
        let (_temp, state_dir) = state_dir();
        let _server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();
        let socket = recorded(&state_dir).unwrap().socket;

        let directory = fs::symlink_metadata(socket.parent().unwrap()).unwrap();
        let metadata = fs::symlink_metadata(&socket).unwrap();

        assert!(directory.is_dir());
        assert_eq!(directory.mode() & MODE_BITS, SOCKET_DIRECTORY_MODE);
        assert_eq!(directory.uid(), geteuid().as_raw());
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.uid(), geteuid().as_raw());
    }

    #[cfg(unix)]
    #[test]
    fn state_directory_others_may_enter_is_served() {
        let (_temp, state_dir) = state_dir();
        set_mode(state_dir.persistent_path(), OTHERS_MAY_ENTER);
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();

        assert_eq!(&running(&state_dir).record.url, server.url());
    }

    #[cfg(unix)]
    #[test_case(GROUP_MAY_WRITE ; "group_may_write")]
    #[test_case(ANYONE_MAY_WRITE ; "anyone_may_write")]
    fn state_directory_others_may_write_is_refused_untouched(mode: u32) {
        let (_temp, state_dir) = state_dir();
        set_mode(state_dir.persistent_path(), mode);

        let error = Instance::claim(&state_dir, SHORT_BUDGET).unwrap_err();

        assert!(
            matches!(error, ServeError::StateDirNotPrivate { mode: refused, .. } if refused == mode),
            "{error}"
        );
        assert!(
            fs::read_dir(state_dir.persistent_path())
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test_case(InTheWay::File ; "file")]
    #[test_case(InTheWay::Directory ; "directory")]
    #[test_case(InTheWay::LinkToASocket ; "link_to_a_socket")]
    #[test_case(InTheWay::OpenSocketDirectory ; "socket_directory_others_may_enter")]
    #[test_case(InTheWay::FileForSocketDirectory ; "file_where_the_socket_directory_goes")]
    #[test_case(InTheWay::LinkedSocketDirectory ; "linked_socket_directory")]
    #[test_case(InTheWay::LinkedDirectoryOfALiveSocket ; "linked_directory_of_a_live_socket")]
    fn what_stands_where_the_socket_goes_is_left_in_place(in_the_way: InTheWay) {
        let (temp, state_dir) = state_dir();
        let directory = socket_directory(&state_dir);
        let socket = socket_path(&state_dir);
        let elsewhere = temp.path().join(ELSEWHERE);
        let socket_elsewhere = elsewhere.join(SOCKET_FILE);
        let (blocked, _live) = match in_the_way {
            InTheWay::File => {
                private_directory(&directory);
                fs::write(&socket, "").unwrap();
                (socket, None)
            }
            InTheWay::Directory => {
                private_directory(&socket);
                (socket, None)
            }
            InTheWay::LinkToASocket => {
                private_directory(&directory);
                drop(UnixListener::bind(&elsewhere).unwrap());
                symlink(&elsewhere, &socket).unwrap();
                (socket, None)
            }
            InTheWay::OpenSocketDirectory => {
                private_directory(&directory);
                set_mode(&directory, OTHERS_MAY_ENTER);
                (directory, None)
            }
            InTheWay::FileForSocketDirectory => {
                fs::write(&directory, "").unwrap();
                (directory, None)
            }
            InTheWay::LinkedSocketDirectory => {
                private_directory(&elsewhere);
                symlink(&elsewhere, &directory).unwrap();
                (directory, None)
            }
            InTheWay::LinkedDirectoryOfALiveSocket => {
                private_directory(&elsewhere);
                let live = UnixListener::bind(&socket_elsewhere).unwrap();
                symlink(&elsewhere, &directory).unwrap();
                (directory, Some(live))
            }
        };
        let blocked_before = entry(&blocked).unwrap();
        let elsewhere_before = entry(&socket_elsewhere);

        let error = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .err()
            .expect(SERVED_ANYWAY);

        assert!(
            matches!(&error, ServeError::SocketInTheWay { path } if *path == blocked),
            "{error}"
        );
        assert_eq!(entry(&blocked), Some(blocked_before));
        assert_eq!(entry(&socket_elsewhere), elsewhere_before);
    }

    #[cfg(unix)]
    #[test]
    fn socket_directory_its_owner_may_not_search_is_reported_with_the_socket_path() {
        if geteuid().is_root() {
            return;
        }
        let (_temp, state_dir) = state_dir();
        let directory = socket_directory(&state_dir);
        private_directory(&directory);
        set_mode(&directory, OWNER_MAY_ONLY_LIST);

        let error = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .err()
            .expect(SERVED_ANYWAY);

        assert!(
            matches!(
                &error,
                ServeError::BindSocket { path, source }
                    if *path == socket_path(&state_dir) && source.kind() == io::ErrorKind::PermissionDenied
            ),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn socket_path_longer_than_bind_takes_is_refused() {
        let (temp, _) = state_dir();
        let long = temp.path().join(LONG_NAME_PART.repeat(MAX_SOCKET_PATH));
        private_directory(&long);
        let state_dir = StateDir::from_path(long);

        let error = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .err()
            .expect(SERVED_ANYWAY);

        assert!(
            matches!(
                error,
                ServeError::SocketPathTooLong {
                    max: MAX_SOCKET_PATH,
                    ..
                }
            ),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn state_directory_below_a_link_is_found() {
        let (temp, _) = state_dir();
        let home = temp.path().join(REAL_HOME);
        private_directory(&home.join(STATE_DIRECTORY));
        let linked_home = temp.path().join(LINKED_HOME);
        symlink(&home, &linked_home).unwrap();
        let state_dir = StateDir::from_path(linked_home.join(STATE_DIRECTORY));
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();

        assert_eq!(&running(&state_dir).record.url, server.url());
    }

    #[test]
    fn what_a_server_that_died_left_is_replaced() {
        let (_temp, state_dir) = state_dir();
        write_record(&state_dir, &closed().record(process::id().wrapping_add(1)));
        #[cfg(unix)]
        {
            private_directory(&socket_directory(&state_dir));
            drop(UnixListener::bind(socket_path(&state_dir)).unwrap());
        }

        let instance = won(&state_dir);
        assert!(recorded(&state_dir).is_none());
        let server = instance
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();

        let running = running(&state_dir);
        assert_eq!(running.record.pid, process::id());
        assert_eq!(&running.record.url, server.url());
    }

    #[test]
    fn record_naming_another_process_is_never_removed() {
        let (_temp, state_dir) = state_dir();
        let instance = won(&state_dir);
        let foreign = process::id().wrapping_add(1);
        write_record(&state_dir, &closed().record(foreign));

        drop(instance);

        assert_eq!(recorded(&state_dir).unwrap().pid, foreign);
    }

    #[test]
    fn stopped_server_withdraws_its_record_and_lets_go() {
        let (_temp, state_dir) = state_dir();
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();

        drop(server);

        assert!(recorded(&state_dir).is_none());
        #[cfg(unix)]
        assert!(!socket_path(&state_dir).exists());
        won(&state_dir);
    }

    #[test_case(false ; "ordinary_restart")]
    #[test_case(true ; "restart_with_migration")]
    fn restart_passes_consent_to_the_running_server(migrate: bool) {
        let (_temp, state_dir) = state_dir();
        let access = Access {
            restarts: Some(Restarts {
                check: Arc::new(|consent| Err(consent.to_string())),
            }),
            ..Access::default()
        };
        let _server = won(&state_dir)
            .serve(
                ANY_PORT,
                access,
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();
        let record = recorded(&state_dir).unwrap();
        let result = if migrate {
            Instance::restart_with_migration(&state_dir, &record, LONG_BUDGET)
        } else {
            Instance::restart(&state_dir, &record, LONG_BUDGET)
        };

        assert!(
            matches!(result, Err(ServeError::Refused { said, .. }) if said == migrate.to_string())
        );
    }

    #[test]
    fn record_is_gone_before_the_port_closes() {
        let (_temp, state_dir) = state_dir();
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();
        let record = recorded(&state_dir).unwrap();
        let addr = record.url.addr();

        Client::new()
            .unwrap()
            .shutdown(&record, REQUEST_TIMEOUT)
            .unwrap();

        while TcpStream::connect_timeout(&addr, REQUEST_TIMEOUT).is_ok() {}
        assert!(recorded(&state_dir).is_none());
        #[cfg(unix)]
        assert!(!record.socket.exists());
        server.wait().unwrap();
    }

    /// A terminal moving a session to the server asks the server's take-over over its socket,
    /// and hears why the server refused it in the server's words.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn moving_a_session_to_the_server_asks_its_take_over() {
        let (_temp, state_dir) = state_dir();
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();

        let moved = move_to_server(&state_dir, SessionId::generate(), ReleaseWhen::Now);

        assert_eq!(moved, Err(TakeOverRefusal::Unknown.to_string()));
        Client::new()
            .unwrap()
            .shutdown(&recorded(&state_dir).unwrap(), REQUEST_TIMEOUT)
            .unwrap();
        server.wait().unwrap();
    }

    #[test]
    fn moving_a_session_without_a_server_says_none_runs() {
        let (_temp, state_dir) = state_dir();

        let moved = move_to_server(&state_dir, SessionId::generate(), ReleaseWhen::Idle);

        assert_eq!(moved, Err(NOT_SERVING.to_owned()));
    }

    #[test]
    fn holder_that_never_publishes_is_reported() {
        let (_temp, state_dir) = state_dir();
        let _holder = try_serve_lock(&state_dir).unwrap().unwrap();

        let error = Instance::claim(&state_dir, SHORT_BUDGET).unwrap_err();

        assert!(matches!(error, ServeError::Unpublished { .. }), "{error}");
    }

    #[test_case(Some(raw_reply(UNAUTHORIZED, "")), Successor::Publishes ; "stale_record_of_a_crashed_server")]
    #[test_case(None, Successor::LetsGo ; "server_that_stopped_listening")]
    fn claimant_polls_past_a_record_that_does_not_answer(
        reply: Option<String>,
        successor: Successor,
    ) {
        let (_served_temp, served) = state_dir();
        let (_temp, state_dir) = state_dir();
        let lock = try_serve_lock(&state_dir).unwrap().unwrap();
        let (fake, asked) = answer_once(reply);
        write_record(&state_dir, &fake.record(process::id()));
        let server = won(&served)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&served),
                no_status(),
                docs,
            )
            .unwrap();

        let claim = thread::scope(|scope| {
            let claimant = scope.spawn(|| Instance::claim(&state_dir, LONG_BUDGET));
            asked.recv_timeout(LONG_BUDGET).expect(NEVER_ASKED);
            match successor {
                Successor::Publishes => write_record(&state_dir, &recorded(&served).unwrap()),
                Successor::LetsGo => drop(lock),
            }
            claimant.join().unwrap().unwrap()
        });

        match (successor, claim) {
            (Successor::Publishes, Claim::Running(running)) => {
                assert_eq!(&running.record.url, server.url());
            }
            (Successor::LetsGo, Claim::Won(_)) => {}
            (_, claim) => panic!("{NOT_WHAT_THE_SUCCESSOR_LEFT}: {claim:?}"),
        }
    }

    #[test]
    fn claimant_reports_a_record_answered_by_another_process() {
        let (_temp, state_dir) = state_dir();
        let _lock = try_serve_lock(&state_dir).unwrap().unwrap();
        let fake = answer_always(raw_reply(JSON_OK, OTHER_PROCESS_CODE));
        write_record(&state_dir, &fake.record(process::id()));

        let error = Instance::claim(&state_dir, LONG_BUDGET).unwrap_err();

        assert!(
            matches!(error, ServeError::Impostor { recorded, .. } if recorded == process::id()),
            "{error}"
        );
    }

    #[test_case(ESCAPE_SEQUENCE_CODE ; "escape_sequence")]
    #[test_case(SHORT_CODE ; "too_short")]
    #[test_case(OTHER_ALPHABET_CODE ; "other_alphabet")]
    fn command_line_never_takes_what_is_not_a_login_code(reply: &str) {
        let fake = answer_always(raw_reply(JSON_OK, reply));

        let error = Client::new()
            .unwrap()
            .login_code(&fake.record(process::id()), REQUEST_TIMEOUT)
            .err()
            .expect(TOOK_THE_REPLY);

        assert!(matches!(error, ServeError::Reply { .. }), "{error}");
    }

    #[test]
    fn client_follows_no_redirect() {
        let (fake, _asked) = answer_once(Some(raw_reply(REDIRECT, "")));

        let error = Client::new()
            .unwrap()
            .login_code(&fake.record(process::id()), REQUEST_TIMEOUT)
            .err()
            .expect(TOOK_THE_REPLY);

        assert!(
            matches!(error, ServeError::Refused { status, .. } if status == StatusCode::TEMPORARY_REDIRECT),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn record_others_may_read_is_not_trusted() {
        let (_temp, state_dir) = state_dir();
        let _lock = try_serve_lock(&state_dir).unwrap().unwrap();
        write_record(&state_dir, &closed().record(process::id()));
        fs::set_permissions(
            record_path(&state_dir),
            fs::Permissions::from_mode(READABLE_BY_OTHERS),
        )
        .unwrap();

        let error = Instance::claim(&state_dir, LONG_BUDGET).unwrap_err();

        assert!(
            matches!(error, ServeError::RecordNotPrivate { mode, .. } if mode == READABLE_BY_OTHERS),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test_case(NotAFile::Directory ; "directory")]
    #[test_case(NotAFile::Fifo ; "fifo_without_a_writer")]
    fn record_that_is_not_a_file_is_refused(kind: NotAFile) {
        let (_temp, state_dir) = state_dir();
        let _lock = try_serve_lock(&state_dir).unwrap().unwrap();
        let path = record_path(&state_dir);
        match kind {
            NotAFile::Directory => fs::create_dir(&path).unwrap(),
            NotAFile::Fifo => {
                let path = CString::new(path.as_os_str().as_bytes()).unwrap();
                // SAFETY: `path` is a NUL-terminated string that outlives the call.
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), FIFO_MODE) }, 0);
            }
        }

        let error = Instance::claim(&state_dir, LONG_BUDGET).unwrap_err();

        assert!(matches!(error, ServeError::RecordNotFile { .. }), "{error}");
    }

    #[test_case("http://127.0.0.1:22837", true ; "ipv4_loopback")]
    #[test_case("http://[::1]:22837", true ; "ipv6_loopback")]
    #[test_case("http://10.0.0.1:22837", true ; "network_address")]
    #[test_case("http://0.0.0.0:22837", false ; "every_address")]
    #[test_case("http://[::]:22837", false ; "every_ipv6_address")]
    #[test_case("http://224.0.0.1:22837", false ; "multicast")]
    #[test_case("https://127.0.0.1:22837", false ; "other_scheme")]
    #[test_case("http://localhost:22837", false ; "name")]
    #[test_case("http://user@127.0.0.1:22837", false ; "user_info")]
    #[test_case("http://127.0.0.1:22837/elsewhere", false ; "path")]
    #[test_case("http://127.0.0.1", false ; "no_port")]
    fn record_names_only_an_http_address_a_client_reaches(url: &str, trusted: bool) {
        assert_eq!(ServerUrl::try_from(url.to_owned()).is_ok(), trusted);
    }

    #[test_case("0.0.0.0:22837", "http://127.0.0.1:22837" ; "every_address")]
    #[test_case("[::]:22837", "http://[::1]:22837" ; "every_ipv6_address")]
    #[test_case("10.0.0.1:22837", "http://10.0.0.1:22837" ; "network_address")]
    fn server_on_every_address_is_reached_on_loopback(bound: &str, url: &str) {
        assert_eq!(
            ServerUrl::from(bound.parse::<SocketAddr>().unwrap()).to_string(),
            url
        );
    }

    #[test]
    fn replace_serves_once_the_running_server_stops() {
        let (_temp, state_dir) = state_dir();
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();
        let running = recorded(&state_dir).unwrap();

        let _successor = Instance::replace(&state_dir, &running, LONG_BUDGET).unwrap();

        server.wait().unwrap();
        assert!(recorded(&state_dir).is_none());
    }

    /// Stands in for a host whose sessions take a while to stop: its stop
    /// says it began, then waits to be let finish.
    struct Stalling {
        began: Sender<()>,
        finish: Mutex<Receiver<()>>,
    }

    impl HostSessions for Stalling {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            Some(Vec::new())
        }

        fn claim(&self, _: &Path) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }
    }

    impl AcpConnector for Stalling {
        fn connect(
            &self,
            _input: AcpInput,
            _output: AcpOutput,
            _max_line: usize,
            _controller: Option<String>,
        ) -> Option<u64> {
            None
        }

        fn shutdown(&self) -> Result<(), AcpStopError> {
            self.began.send(())?;
            self.finish.lock().unwrap().recv()?;
            Ok(())
        }
    }

    #[test]
    fn claim_is_held_until_the_sessions_stopped() {
        let (_temp, state_dir) = state_dir();
        let (began, stopping) = mpsc::channel();
        let (finish, finishing) = mpsc::channel();
        let host = Arc::new(Stalling {
            began,
            finish: Mutex::new(finishing),
        });
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                host,
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();
        let stopped = thread::spawn(move || drop(server));

        stopping.recv_timeout(LONG_BUDGET).unwrap();
        let claimed_while_stopping = Instance::try_claim(&state_dir).unwrap().is_some();
        finish.send(()).unwrap();
        stopped.join().unwrap();

        assert!(!claimed_while_stopping, "{SESSIONS_STILL_STOPPING}");
        assert!(recorded(&state_dir).is_none());
        won(&state_dir);
    }

    /// Stands in for a host whose sessions do not stop.
    struct Refusing;

    impl HostSessions for Refusing {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            Some(Vec::new())
        }

        fn claim(&self, _: &Path) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }
    }

    impl AcpConnector for Refusing {
        fn connect(
            &self,
            _input: AcpInput,
            _output: AcpOutput,
            _max_line: usize,
            _controller: Option<String>,
        ) -> Option<u64> {
            None
        }

        fn shutdown(&self) -> Result<(), AcpStopError> {
            Err(STOP_REFUSED.into())
        }
    }

    /// Asks `server` to stop and waits for it, failing rather than blocking
    /// when its stop never ends.
    fn stop_within(server: Server) -> Result<(), ServeError> {
        server.stop.cancel();
        let (stopped, stopping) = mpsc::channel();
        thread::spawn(move || stopped.send(server.wait()));
        stopping.recv_timeout(LONG_BUDGET).expect(STOP_HUNG)
    }

    #[test]
    fn failed_stop_keeps_the_claim_while_the_process_lives() {
        let (_temp, state_dir) = state_dir();
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                Arc::new(Refusing),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();

        let stopped = stop_within(server);

        assert!(
            matches!(&stopped, Err(ServeError::AcpStop(error)) if error.to_string() == STOP_REFUSED),
            "{stopped:?}"
        );
        assert!(
            Instance::try_claim(&state_dir).unwrap().is_none(),
            "{SESSIONS_LEFT_RUNNING}"
        );
        assert!(recorded(&state_dir).is_none());
    }

    #[test]
    fn stop_past_its_deadline_keeps_the_claim_while_the_process_lives() {
        let (_temp, state_dir) = state_dir();
        let (began, _stopping) = mpsc::channel();
        let (finish, finishing) = mpsc::channel();
        let host = Arc::new(Stalling {
            began,
            finish: Mutex::new(finishing),
        });
        let socket_limits = SocketLimits {
            stop_deadline: TINY_DEADLINE,
            ..SOCKET_LIMITS
        };
        let server = Server::start(
            ANY_PORT,
            state_dir.clone(),
            Some(won(&state_dir)),
            SERVE_LIMITS,
            socket_limits,
            Access::default(),
            host,
            projects_of(&state_dir),
            no_status(),
            docs,
            offline(),
        )
        .unwrap();

        let stopped = stop_within(server);
        let claimed_after = Instance::try_claim(&state_dir).unwrap().is_some();
        finish.send(()).unwrap();

        assert!(
            matches!(stopped, Err(ServeError::AcpStopTimedOut { deadline }) if deadline == TINY_DEADLINE),
            "{stopped:?}"
        );
        assert!(!claimed_after, "{SESSIONS_LEFT_RUNNING}");
    }

    /// A worktree git that its timeout's kill left running, once its change
    /// has ended, keeps the stop unclean and the claim held while it lives.
    #[cfg(unix)]
    #[test]
    fn git_a_timeout_left_running_keeps_the_claim() {
        let (_temp, state_dir) = state_dir();
        let (groups, ignoring) = ProcessGroups::ignoring_kills();
        let projects = projects_of(&state_dir).running_apart_in(groups.clone());
        let changing = projects.changing();
        let server = won(&state_dir)
            .serve(
                ANY_PORT,
                Access::default(),
                echo(),
                projects,
                no_status(),
                docs,
            )
            .unwrap();
        let change = changing.start();
        let mut git = process::Command::new(SLEEP);
        git.arg(LONGER_THAN_THE_TEST);

        let timed_out = run_apart(git, GIT_TIMEOUT, &groups);
        drop(change);
        let tracked = groups.running_within(GIT_TRACKED_WITHIN);
        let stopped = stop_within(server);
        let claimed_while_it_lives = Instance::try_claim(&state_dir).unwrap().is_some();
        drop(ignoring);
        let settled = groups.stop_within(GIT_TRACKED_WITHIN);

        assert!(
            matches!(timed_out, Err(ProcessError::Timeout(GIT_TIMEOUT))),
            "{:?}",
            timed_out.err()
        );
        assert!(
            matches!(stopped, Err(ServeError::ChangesUnfinished)),
            "{stopped:?}"
        );
        assert_eq!(tracked.len(), 1, "{NOTHING_LEFT}");
        assert!(!claimed_while_it_lives, "{GIT_LEFT_RUNNING}");
        assert!(settled, "{NEVER_SETTLED}");
    }
}
