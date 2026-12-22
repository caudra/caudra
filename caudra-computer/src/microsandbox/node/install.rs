use std::path::{Path, PathBuf};
use std::time::Duration;

use caudra_storage::id::ComputerId;
use microsandbox::sandbox::{FsOpenOptions, SandboxStatus};
use microsandbox::{ExecEvent, Sandbox, Sandboxes};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

use super::artifact::MAX_ARCHIVE;
use super::{BuildPin, LinkLock, NodeArchive, NodeDevices};
use crate::backend::BackendError;
use crate::microsandbox::{MicrosandboxBackend, backend_error};

const PREPARE: &str = include_str!("../../../../computer-images/prepare-node.sh");
const INSTALLER: &str = include_str!("../../../../computer-images/install-node.sh");
const ARCHIVE: &str = "/opt/caudra-node/staging/caudra.tar.gz";
const INSTALL_LIMIT: Duration = Duration::from_secs(300);
const ACTION_LIMIT: Duration = Duration::from_secs(90);
const CHUNK: usize = 256 << 10;
const MAX_REPLY: usize = 4096;
const NEEDS_INSTALL: i32 = 4;
const FAILED: &str = "Could not verify or install Caudra on the computer's private disk.";
const UNSAFE_HOME: &str = "Could not prepare private Caudra state for the computer's user.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeTransport {
    /// A private route, which stays with the VM until it is removed, so its system cannot be
    /// captured.
    Vsock,
    Pipe,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Installation {
    Current,
    Reactivated,
    Installed,
}

impl MicrosandboxBackend {
    pub async fn install_cached_node(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        user: &str,
        pin: BuildPin,
    ) -> Result<Installation, BackendError> {
        let (devices, home, transport, archive) =
            self.node_inputs(name, id, private_home, pin).await?;
        let _lock =
            NodeDevices::after_release(|| LinkLock::acquire(&devices.route.host_socket)).await?;
        devices
            .reconcile(
                &self.sandboxes,
                name,
                home.as_deref(),
                transport,
                user,
                archive,
            )
            .await
    }

    pub(super) async fn node_inputs(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        pin: BuildPin,
    ) -> Result<(NodeDevices, Option<PathBuf>, NodeTransport, NodeArchive), BackendError> {
        let (devices, home, transport) = self.node_devices(name, id, private_home).await?;
        let root = self.context.config().home();
        let archive = spawn_blocking(move || pin.cached(&root))
            .await
            .map_err(|_| failed())?
            .map_err(|error| BackendError::Invalid(error.to_string()))?;
        Ok((devices, home, transport, archive))
    }

    async fn node_devices(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
    ) -> Result<(NodeDevices, Option<PathBuf>, NodeTransport), BackendError> {
        let devices = NodeDevices::existing(&self.context.config().home(), id)?;
        let home = private_home
            .then(|| self.homes.existing(&id.to_string()))
            .transpose()?;
        let (saved, _) = self.configs(name).await?;
        let transport = if saved.spec.vsock.routes.is_empty() {
            NodeTransport::Pipe
        } else {
            NodeTransport::Vsock
        };
        Ok((devices, home, transport))
    }

    pub(in crate::microsandbox) async fn check_node_devices(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
    ) -> Result<(), BackendError> {
        let (devices, home, transport) = self.node_devices(name, id, private_home).await?;
        devices
            .running(&self.sandboxes, name, home.as_deref(), transport)
            .await
            .map(drop)
    }
}

impl NodeDevices {
    pub async fn reconcile(
        &self,
        sandboxes: &Sandboxes,
        name: &str,
        home: Option<&Path>,
        transport: NodeTransport,
        user: &str,
        archive: NodeArchive,
    ) -> Result<Installation, BackendError> {
        let vm = self.running(sandboxes, name, home, transport).await?;
        timeout(INSTALL_LIMIT, async {
            if !matches!(user, "ubuntu" | "kali") || run(&vm, PREPARE, &[user]).await? != 0 {
                return Err(BackendError::Invalid(UNSAFE_HOME.into()));
            }
            install(&vm, archive).await
        })
        .await
        .map_err(|_| BackendError::TimedOut(INSTALL_LIMIT))?
    }

    pub(super) async fn running(
        &self,
        sandboxes: &Sandboxes,
        name: &str,
        home: Option<&Path>,
        transport: NodeTransport,
    ) -> Result<Sandbox, BackendError> {
        let record = sandboxes
            .get_for_control(name)
            .await
            .map_err(backend_error)?;
        let active = record.active_config().map_err(backend_error)?;
        if record.status_snapshot() != SandboxStatus::Running || active.is_none() {
            return Err(BackendError::NotRunning(name.to_owned()));
        }
        for config in [Some(record.config().map_err(backend_error)?), active]
            .into_iter()
            .flatten()
        {
            self.verify_over(transport, &config, home)?;
        }
        sandboxes.get(name).await.map_err(backend_error)
    }
}

pub(super) async fn check_launch(
    vm: &Sandbox,
    user: &str,
    archive: &NodeArchive,
) -> Result<(), BackendError> {
    if !matches!(user, "ubuntu" | "kali") || run(vm, PREPARE, &[user, "verify"]).await? != 0 {
        return Err(BackendError::Invalid(UNSAFE_HOME.into()));
    }
    let args = [
        "check",
        &archive.pin.tag(),
        archive.target().triple(),
        &archive.archive_sha256(),
        &archive.binary_sha256(),
    ];
    if run(vm, INSTALLER, &args).await? != 0 {
        return Err(failed());
    }
    Ok(())
}

fn failed() -> BackendError {
    BackendError::Runtime(FAILED.into())
}

async fn run(vm: &Sandbox, script: &str, args: &[&str]) -> Result<i32, BackendError> {
    let mut handle = vm
        .exec_stream_with("/usr/bin/env", |opts| {
            opts.user("root")
                .cwd("/")
                .timeout(ACTION_LIMIT)
                .tty(false)
                .stdin_null()
                .args(["-i", "/bin/sh", "-ec", script, "caudra-install-node"])
                .args(args.iter().copied())
        })
        .await
        .map_err(|_| failed())?;
    let mut remaining = MAX_REPLY;
    while let Some(event) = handle.recv().await {
        match event {
            ExecEvent::Started { .. } => (),
            ExecEvent::Exited { code } => {
                handle.wait().await.map_err(|_| failed())?;
                return Ok(code);
            }
            ExecEvent::Stdout(data) | ExecEvent::Stderr(data) if data.len() <= remaining => {
                remaining -= data.len()
            }
            _ => {
                let _ = handle.kill().await;
                return Err(failed());
            }
        }
    }
    Err(failed())
}

async fn install(vm: &Sandbox, archive: NodeArchive) -> Result<Installation, BackendError> {
    let tag = archive.pin.tag();
    let target = archive.target().triple();
    let digest = archive.archive_sha256();
    let binary = archive.binary_sha256();
    let action =
        async |name: &str| run(vm, INSTALLER, &[name, &tag, target, &digest, &binary]).await;
    match action("check").await? {
        0 => return Ok(Installation::Current),
        NEEDS_INSTALL => (),
        _ => return Err(failed()),
    }
    match action("activate").await? {
        0 if action("check").await? == 0 => return Ok(Installation::Reactivated),
        NEEDS_INSTALL => (),
        _ => return Err(failed()),
    }
    if action("prepare").await? != 0 {
        return Err(failed());
    }
    let fs = vm.fs();
    let options = FsOpenOptions {
        write: true,
        ..FsOpenOptions::default()
    };
    let handle = fs.open_file(ARCHIVE, options).await.map_err(|_| failed())?;
    let transferred = async {
        let mut source = File::from_std(archive.file);
        let mut buffer = vec![0; CHUNK];
        let mut offset = 0;
        loop {
            let count = source.read(&mut buffer).await.map_err(|_| failed())?;
            if count == 0 {
                return Ok(());
            }
            if offset + count as u64 > MAX_ARCHIVE {
                return Err(failed());
            }
            fs.write_handle(&handle, offset, &buffer[..count])
                .await
                .map_err(|_| failed())?;
            offset += count as u64;
        }
    }
    .await;
    let closed = fs.close_handle(handle).await;
    transferred?;
    closed.map_err(|_| failed())?;
    if action("install").await? != 0 || action("check").await? != 0 {
        return Err(failed());
    }
    Ok(Installation::Installed)
}
