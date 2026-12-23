mod artifact;
mod install;
mod pipe;
mod process;
pub mod release;

use std::fs::{self, File, Permissions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use caudra_storage::id::ComputerId;
use microsandbox::Sandboxes;
use microsandbox::sandbox::{
    DiskImageFormat, MountOptions, SandboxBuilder, SandboxConfig, SandboxModificationBuilder,
    SandboxStatus, VolumeMount, VsockRouteSpec, VsockSocketType,
};
use rustix::process::geteuid;
use tokio::net::{UnixListener, UnixStream};
use tokio::time::{sleep, timeout};

use super::backend_error;
use super::homes::{Homes, check_locked, private_disk};
use super::templates::home_mount;
use crate::backend::BackendError;
pub use artifact::{
    ArtifactError, BuildPin, GuestTarget, NodeArchive, RequiredBuild, matching_builds,
};
pub use caudra_link::{COMPUTER_PROTOCOL_VERSION, WIRE_VERSION};
pub use install::{Installation, NodeTransport};
pub use pipe::relay_pipe;
pub use process::{MANAGED_NODE, NodeBootstrap, NodeLaunch, NodeProcess};

pub const NODE_PORT: u32 = 49001;
const DIRECTORY: &str = "caudra-nodes";
const INSTALL: &str = "/opt/caudra-node";
const STATE: &str = "/var/lib/caudra-node";
const EXT4: &str = "ext4";
const OWNER_ONLY: u32 = 0o600;
const OTHER_ACCESS: u32 = 0o077;
const WRONG_DEVICES: &str = "the computer's node disks or private link do not match this computer";
const INSTALL_GIB: u32 = 2;
const STATE_GIB: u32 = 1;
const RELEASE_LIMIT: Duration = Duration::from_secs(10);
const RETRY_LOCK: Duration = Duration::from_millis(50);

pub struct NodeDevices {
    install: PathBuf,
    state: PathBuf,
    route: VsockRouteSpec,
}

impl NodeDevices {
    pub(super) async fn provision(root: &Path, id: ComputerId) -> Option<Self> {
        let disks = Homes::under(root, DIRECTORY);
        let missing = |key: &str| matches!(disks.path(key).and_then(fs::symlink_metadata), Err(error) if error.kind() == ErrorKind::NotFound);
        let result = if missing(&id.body()) && missing(&state_id(id)) {
            Self::create(root, id).await
        } else {
            Self::existing(root, id)
        };
        result.inspect_err(|error| tracing::warn!(computer = %id, %error, "starting without private Caudra disks")).ok()
    }

    pub async fn configure_stopped(
        sandboxes: &Sandboxes,
        root: &Path,
        name: &str,
        id: ComputerId,
        private_home: bool,
        enabled: bool,
    ) -> Result<(), BackendError> {
        let home = private_home
            .then(|| Homes::new(root).existing(&id.to_string()))
            .transpose()?;
        let home = home.as_deref();
        let record = sandboxes
            .get_for_control(name)
            .await
            .map_err(backend_error)?;
        let saved = record.config().map_err(backend_error)?;
        let bare = matches!(home_mount(&saved), Ok(path) if path == home);
        if bare && !enabled {
            return Ok(());
        }
        if record.status_snapshot() != SandboxStatus::Stopped {
            return Err(BackendError::StillRunning(name.into()));
        }
        let sandbox = sandboxes.get(name).await.map_err(backend_error)?;
        let (change, expected) = if bare {
            let Some(devices) = Self::provision(root, id).await else {
                return Ok(());
            };
            (devices.attach_disks(sandbox.modify()), Some(devices))
        } else {
            Self::existing(root, id)?.verify_disks_only(&saved, home)?;
            if enabled {
                return Ok(());
            }
            (
                sandbox.modify().remove_mount(INSTALL).remove_mount(STATE),
                None,
            )
        };
        let plan = change.next_start().apply().await.map_err(backend_error)?;
        let record = sandboxes
            .get_for_control(name)
            .await
            .map_err(backend_error)?;
        if !plan.conflicts.is_empty() || record.status_snapshot() != SandboxStatus::Stopped {
            return Err(BackendError::Invalid(WRONG_DEVICES.into()));
        }
        let saved = record.config().map_err(backend_error)?;
        match expected {
            Some(devices) => devices.verify_disks_only(&saved, home),
            None if home_mount(&saved)? == home => Ok(()),
            None => Err(BackendError::Invalid(WRONG_DEVICES.into())),
        }
    }

    pub async fn create(home: &Path, id: ComputerId) -> Result<Self, BackendError> {
        let disks = Homes::under(home, DIRECTORY);
        let install = id.body();
        disks.create(&install, INSTALL_GIB).await?;
        if let Err(error) = disks.create(&state_id(id), STATE_GIB).await {
            disks.remove(&install)?;
            return Err(error);
        }
        Self::existing(home, id)
    }

    pub fn existing(home: &Path, id: ComputerId) -> Result<Self, BackendError> {
        let disks = Homes::under(home, DIRECTORY);
        let install = disks.existing(&id.body())?;
        let state = disks.existing(&state_id(id))?;
        let route = VsockRouteSpec {
            host_socket: install.with_extension("sock"),
            port: NODE_PORT,
            socket_type: VsockSocketType::Stream,
        };
        Ok(Self {
            install,
            state,
            route,
        })
    }

    pub fn remove(home: &Path, id: ComputerId) -> Result<(), BackendError> {
        Self::try_remove(home, id).map_err(link_error)?
    }

    pub(super) async fn remove_after_stop(home: &Path, id: ComputerId) -> Result<(), BackendError> {
        Self::after_release(|| Self::try_remove(home, id)).await?
    }

    async fn after_release<T>(
        mut acquire: impl FnMut() -> io::Result<T>,
    ) -> Result<T, BackendError> {
        timeout(RELEASE_LIMIT, async {
            loop {
                match acquire() {
                    Err(error) if error.kind() == ErrorKind::WouldBlock => sleep(RETRY_LOCK).await,
                    result => return result.map_err(link_error),
                }
            }
        })
        .await
        .map_err(|_| BackendError::TimedOut(RELEASE_LIMIT))?
    }

    fn try_remove(home: &Path, id: ComputerId) -> io::Result<Result<(), BackendError>> {
        let disks = Homes::under(home, DIRECTORY);
        let socket = match disks.path(&id.body()) {
            Ok(path) => path.with_extension("sock"),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Ok(())),
            Err(error) => return Err(error),
        };
        let _lock = LinkLock::acquire(&socket)?;
        Ok(disks
            .remove(&state_id(id))
            .and_then(|()| disks.remove(&id.body())))
    }

    fn mounts(&self) -> [VolumeMount; 2] {
        [(&self.install, INSTALL), (&self.state, STATE)].map(|(host, guest)| {
            VolumeMount::DiskImage {
                host: host.clone(),
                guest: guest.to_owned(),
                format: DiskImageFormat::Raw,
                fstype: Some(EXT4.to_owned()),
                options: node_options(guest),
            }
        })
    }

    pub fn attach(&self, builder: SandboxBuilder, transport: NodeTransport) -> SandboxBuilder {
        let builder = self
            .mounts()
            .into_iter()
            .fold(builder, SandboxBuilder::add_volume_mount);
        match transport {
            NodeTransport::Vsock => builder.vsock_route(self.route.clone()),
            NodeTransport::Pipe => builder,
        }
    }

    pub fn attach_disks(&self, builder: SandboxModificationBuilder) -> SandboxModificationBuilder {
        self.mounts()
            .into_iter()
            .fold(builder, SandboxModificationBuilder::mount)
    }

    pub(super) fn verify_over(
        &self,
        transport: NodeTransport,
        config: &SandboxConfig,
        home: Option<&Path>,
    ) -> Result<(), BackendError> {
        match transport {
            NodeTransport::Vsock => self.verify(config, home),
            NodeTransport::Pipe => self.verify_disks_only(config, home),
        }
    }

    pub fn verify(&self, config: &SandboxConfig, home: Option<&Path>) -> Result<(), BackendError> {
        self.verify_devices(config, home, std::slice::from_ref(&self.route))
    }

    pub fn verify_disks_only(
        &self,
        config: &SandboxConfig,
        home: Option<&Path>,
    ) -> Result<(), BackendError> {
        self.verify_devices(config, home, &[])
    }

    fn verify_devices(
        &self,
        config: &SandboxConfig,
        home: Option<&Path>,
        routes: &[VsockRouteSpec],
    ) -> Result<(), BackendError> {
        let mounts = &config.spec.mounts;
        let disk = |path: &Path, target: &str, expected: MountOptions| {
            mounts.iter().any(|mount| matches!(mount,
                VolumeMount::DiskImage { host, guest, format: DiskImageFormat::Raw, fstype: Some(fs), options }
                if host == path && guest == target && fs == EXT4 && *options == expected
            ))
        };
        if config.spec.vsock.routes.as_slice() != routes
            || mounts.len() != 2 + usize::from(home.is_some())
            || home.is_some_and(|path| !disk(path, "/home", MountOptions::default()))
            || !disk(&self.install, INSTALL, node_options(INSTALL))
            || !disk(&self.state, STATE, node_options(STATE))
        {
            return Err(BackendError::Invalid(WRONG_DEVICES.into()));
        }
        Ok(())
    }

    pub fn listen(&self) -> io::Result<NodeListener> {
        let path = &self.route.host_socket;
        let lock = LinkLock::acquire(path)?;
        private_disk(&self.install)?;
        private_disk(&self.state)?;
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, Permissions::from_mode(OWNER_ONLY))?;
        Ok(NodeListener {
            listener,
            socket: fs::symlink_metadata(path)?,
            lock,
        })
    }
}

pub(super) fn is_node_mount(guest: &str) -> bool {
    [INSTALL, STATE].contains(&guest)
}

fn node_options(target: &str) -> MountOptions {
    MountOptions {
        nodev: true,
        nosuid: true,
        noexec: target == STATE,
        ..MountOptions::default()
    }
}

fn link_error(error: io::Error) -> BackendError {
    BackendError::Runtime(format!("cannot lock the computer's private link: {error}"))
}

struct LinkLock {
    socket: PathBuf,
    file: File,
}

impl LinkLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        let lock_path = path.with_extension("lock");
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(OWNER_ONLY)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&lock_path)?;
        lock.try_lock().map_err(io::Error::from)?;
        check_locked(&lock_path, &lock)?;
        let guard = Self {
            socket: path.to_owned(),
            file: lock,
        };
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() && meta.nlink() == 1 && private(&meta) => {
                fs::remove_file(path)?
            }
            Ok(_) => return Err(ErrorKind::PermissionDenied.into()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(guard)
    }
}

impl Drop for LinkLock {
    fn drop(&mut self) {
        let path = self.socket.with_extension("lock");
        if check_locked(&path, &self.file).is_ok() {
            let _ = fs::remove_file(path);
        }
    }
}

fn private(metadata: &fs::Metadata) -> bool {
    metadata.uid() == geteuid().as_raw() && metadata.mode() & OTHER_ACCESS == 0
}

fn state_id(id: ComputerId) -> String {
    format!("{}-state", id.body())
}

pub struct NodeListener {
    listener: UnixListener,
    socket: fs::Metadata,
    lock: LinkLock,
}

impl Drop for NodeListener {
    fn drop(&mut self) {
        let path = &self.lock.socket;
        if let Ok(entry) = fs::symlink_metadata(path)
            && self.socket.dev() == entry.dev()
            && self.socket.ino() == entry.ino()
        {
            let _ = fs::remove_file(path);
        }
    }
}

impl NodeListener {
    pub async fn accept(&self) -> io::Result<UnixStream> {
        self.listener.accept().await.map(|(stream, _)| stream)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;

    use caudra_storage::id::ComputerId;
    use microsandbox::sandbox::{SandboxConfig, VolumeMount};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{NodeDevices, OWNER_ONLY};

    #[tokio::test]
    async fn stopped_vm_cleanup_waits_for_the_private_link() {
        let home = TempDir::new_in("/tmp").unwrap();
        let id = ComputerId::generate();
        let devices = NodeDevices::create(home.path(), id).await.unwrap();
        let listener = devices.listen().unwrap();
        let cleanup = NodeDevices::remove_after_stop(home.path(), id);
        tokio::pin!(cleanup);
        tokio::select! {
            biased;
            result = &mut cleanup => panic!("cleanup before link release: {result:?}"),
            () = tokio::task::yield_now() => (),
        }
        drop(listener);
        cleanup.await.unwrap();
        assert!(!devices.install.exists() && !devices.state.exists());
    }

    #[test_case(true; "swapped_backing")]
    #[test_case(false; "executable_state")]
    #[tokio::test]
    async fn verifies_exact_bindings(swap: bool) {
        let home = TempDir::new().unwrap();
        let devices = NodeDevices::create(home.path(), ComputerId::generate())
            .await
            .unwrap();
        let mut config = SandboxConfig::default();
        config.spec.mounts = devices.mounts().into();
        config.spec.vsock.routes.push(devices.route.clone());
        assert!(devices.verify(&config, None).is_ok());
        config.spec.vsock.routes.push(devices.route.clone());
        assert!(devices.verify(&config, None).is_err());
        config.spec.vsock.routes.remove(0);
        config.spec.vsock.routes[0].host_socket = devices.state.clone();
        assert!(devices.verify(&config, None).is_err());
        config.spec.vsock.routes[0] = devices.route.clone();
        if let VolumeMount::DiskImage { host, options, .. } = &mut config.spec.mounts[1] {
            if swap {
                *host = devices.install.clone();
            } else {
                options.noexec = false;
            }
        }
        assert!(devices.verify(&config, None).is_err());
    }

    #[test_case(true; "symlink")]
    #[test_case(false; "regular_file")]
    #[tokio::test]
    async fn replaces_only_stale_private_sockets(symbolic: bool) {
        let home = TempDir::new_in("/tmp").unwrap();
        let id = ComputerId::generate();
        let devices = NodeDevices::create(home.path(), id).await.unwrap();
        let path = &devices.route.host_socket;
        drop(UnixListener::bind(path).unwrap());
        fs::set_permissions(path, Permissions::from_mode(OWNER_ONLY)).unwrap();
        let listener = devices.listen().unwrap();
        assert!(devices.listen().is_err());
        assert!(NodeDevices::remove(home.path(), id).is_err());
        fs::remove_file(path).unwrap();
        if symbolic {
            symlink(&devices.install, path).unwrap();
        } else {
            fs::write(path, b"other").unwrap();
        }
        drop(listener);
        assert!(devices.listen().is_err());
        assert!(path.exists());
        fs::remove_file(path).unwrap();
        drop(devices.listen().unwrap());
        assert!(!path.exists());
        NodeDevices::remove(home.path(), id).unwrap();
        assert!(!path.with_extension("lock").exists());
        assert!(devices.listen().is_err());
    }
}
