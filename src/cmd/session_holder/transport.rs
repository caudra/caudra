use std::env;
use std::fs::{self, Permissions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{self, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use caudra_storage::StateDir;
use caudra_storage::id::GenerationId;
use caudra_terminal_holder::{Scope, same_user, secure_dir};
use color_eyre::eyre::{Report, Result, WrapErr, ensure, eyre};
use futures_lite::future;
use rustix::process::setsid;
use smol::{Async, Timer, process};
use tempfile::Builder;
use uuid::{Uuid, Version};

use crate::cmd::{SESSION_HOLDER_COMMAND, SESSION_HOLDER_ENV, restart};

const DIRECTORY: &str = "session-holders";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const START_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_DELAY: Duration = Duration::from_millis(20);
const ERROR_BYTES: usize = 4096;
const SHORT_ROOT: &str = "/tmp";
const PRIVATE_MODE: u32 = 0o700;
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Set once `systemd-run` started a session host that exited before it listened, while one
/// started on its own listened.
static UNSCOPED: AtomicBool = AtomicBool::new(false);

static BUILD: LazyLock<String> = LazyLock::new(|| {
    #[cfg(target_os = "linux")]
    let metadata = fs::metadata("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let metadata = env::current_exe().and_then(fs::metadata);

    let Ok(file) = metadata else {
        return VERSION.to_owned();
    };
    let mut hash = DefaultHasher::new();
    (
        file.dev(),
        file.ino(),
        file.len(),
        file.mtime(),
        file.mtime_nsec(),
    )
        .hash(&mut hash);
    format!("{VERSION}+{:016x}", hash.finish())
});

pub(super) fn new_generation() -> String {
    Uuid::from_bytes(*GenerationId::generate().as_bytes()).to_string()
}

pub(super) fn build() -> String {
    BUILD.clone()
}

pub(super) fn dir(storage: &StateDir) -> PathBuf {
    storage.path().join(DIRECTORY)
}

pub(super) fn setup(dir: &Path) -> Result<()> {
    // On macOS current_exe can point at a different binary after an update.
    LazyLock::force(&BUILD);
    secure_dir(dir)?;
    Ok(())
}

fn socket_name(generation: &str) -> Result<String> {
    let id = Uuid::parse_str(generation)?;
    ensure!(
        id.get_version() == Some(Version::SortRand) && id.to_string() == generation,
        "Invalid session host generation"
    );
    Ok(format!("{}.sock", id.simple()))
}

fn with_socket<T>(
    dir: &Path,
    generation: &str,
    use_path: impl FnOnce(&Path) -> io::Result<T>,
) -> Result<T> {
    let name = socket_name(generation)?;
    let socket = dir.join(&name);
    if SocketAddr::from_pathname(&socket).is_ok() {
        return Ok(use_path(&socket)?);
    }

    // Only the address passed to bind/connect must fit sun_path. The socket
    // stays in the state directory after the temporary alias disappears.
    let short = Builder::new()
        .permissions(Permissions::from_mode(PRIVATE_MODE))
        .tempdir_in(SHORT_ROOT)?;
    let alias = short.path().join(DIRECTORY);
    symlink(path::absolute(dir)?, &alias)?;
    Ok(use_path(&alias.join(name))?)
}

pub(super) fn listen(dir: &Path, generation: &str) -> Result<UnixListener> {
    with_socket(dir, generation, |path| UnixListener::bind(path))
}

pub(super) fn remove(dir: &Path, generation: &str) {
    if let Ok(name) = socket_name(generation) {
        let _ = fs::remove_file(dir.join(name));
    }
}

pub(super) fn connect(dir: &Path, generation: &str) -> Result<UnixStream> {
    let stream = with_socket(dir, generation, |path| {
        let timeout = async {
            Timer::after(CONNECT_TIMEOUT).await;
            Err(io::Error::from(ErrorKind::TimedOut))
        };
        let socket = smol::block_on(future::or(Async::<UnixStream>::connect(path), timeout))?;
        socket.into_inner()
    })?;
    stream.set_nonblocking(false)?;
    check_peer(&stream)?;
    Ok(stream)
}

pub(super) fn check_peer(stream: &UnixStream) -> Result<()> {
    ensure!(
        same_user(stream)?,
        "Session host peer belongs to another user"
    );
    Ok(())
}

pub(super) fn detach() -> Result<()> {
    setsid().wrap_err("Could not detach the session host")?;
    LazyLock::force(&BUILD);
    Ok(())
}

/// Why a session host did not start.
enum Unstarted {
    /// It exited before it listened, as it does when `systemd-run` starts no scope.
    Exited(Report),
    Failed(Report),
}

impl From<Unstarted> for Report {
    fn from(unstarted: Unstarted) -> Self {
        match unstarted {
            Unstarted::Exited(report) | Unstarted::Failed(report) => report,
        }
    }
}

/// Starts a session host in a systemd scope when this process runs in a service, and on its own
/// once a scoped host exited before it listened and an unscoped one then started.
pub(super) fn launch(dir: &Path) -> Result<String> {
    let binary =
        restart::invoked_binary().ok_or_else(|| eyre!("Cannot locate the Caudra executable"))?;
    let Some(scope) = Scope::detect().filter(|_| !UNSCOPED.load(Ordering::Relaxed)) else {
        return Ok(start(dir, &binary, None)?);
    };
    match start(dir, &binary, Some(&scope)) {
        Err(Unstarted::Exited(scoped)) => {
            let generation = start(dir, &binary, None)?;
            UNSCOPED.store(true, Ordering::Relaxed);
            tracing::warn!(
                error = %format!("{scoped:#}"),
                "systemd-run did not start session hosts in a scope, so they end when the service stops or restarts"
            );
            Ok(generation)
        }
        started => Ok(started?),
    }
}

fn failed(error: io::Error) -> Unstarted {
    Unstarted::Failed(error.into())
}

fn start(dir: &Path, binary: &Path, scope: Option<&Scope>) -> Result<String, Unstarted> {
    let generation = new_generation();
    let mut command = match scope {
        Some(scope) => {
            // Scope::command clears the environment for terminal holders.
            let mut command = scope.command(binary, &generation);
            command.envs(env::vars_os());
            command
        }
        None => Command::new(binary),
    };
    // An older executable must reject the command, not run another Serve.
    command
        .arg(SESSION_HOLDER_COMMAND)
        .args(env::args_os().skip(1))
        .env(SESSION_HOLDER_ENV, &generation);
    let errors = tempfile::tempfile_in(dir).map_err(failed)?;
    let mut child = process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors.try_clone().map_err(failed)?)
        .reap_on_drop(true)
        .spawn()
        .wrap_err("Could not start the session host")
        .map_err(Unstarted::Failed)?;

    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Some(status) = child.try_status().map_err(failed)? {
            remove(dir, &generation);
            let mut buf = [0; ERROR_BYTES];
            let len = errors.read_at(&mut buf, 0).unwrap_or_default();
            let detail = String::from_utf8_lossy(&buf[..len]);
            return Err(Unstarted::Exited(eyre!(
                "Session host exited before it was ready ({status}). {}",
                detail.trim()
            )));
        }
        let Err(error) = connect(dir, &generation) else {
            return Ok(generation);
        };
        if Instant::now() >= deadline {
            let _ = child.kill();
            remove(dir, &generation);
            return Err(Unstarted::Failed(
                error.wrap_err("Timed out waiting for the session host"),
            ));
        }
        thread::sleep(RETRY_DELAY);
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::StateDir;
    use smol::Async;
    use test_case::test_case;

    use super::{SHORT_ROOT, check_peer, connect, dir, listen, new_generation, remove, setup};

    #[test_case(1; "short_state_path")]
    #[test_case(150; "state_path_longer_than_sun_path")]
    fn a_host_accepts_connections_until_its_generation_is_removed(length: usize) {
        let temp = tempfile::tempdir_in(SHORT_ROOT).unwrap();
        let state = StateDir::from_path(temp.path().join("s".repeat(length)));
        let dir = dir(&state);
        setup(&dir).unwrap();
        let generation = new_generation();
        let listener = Async::new(listen(&dir, &generation).unwrap()).unwrap();
        assert!(listen(&dir, &generation).is_err());
        remove(&dir, &new_generation());
        let _client = connect(&dir, &generation).unwrap();
        let (peer, _) = smol::block_on(listener.accept()).unwrap();
        check_peer(peer.get_ref()).unwrap();
        remove(&dir, &generation);
        assert!(connect(&dir, &generation).is_err());
    }
}
