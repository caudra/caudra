use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use caudra_storage::id::ComputerId;
use microsandbox::sandbox::{
    PullPolicy, SandboxBuilder, SandboxConfig, SandboxStatus, VolumeMount,
};
use microsandbox::snapshot::SnapshotVerifyCoverage;
use microsandbox::{
    Checkpoint, Context, Image, MicrosandboxError, Snapshot, SnapshotSourceStatus,
    SnapshotStateKind,
};

use super::node::{NodeDevices, is_node_mount};
use super::policy::{compile_policy, with_policy};
use super::{
    MIB_PER_GIB, MicrosandboxBackend, backend_error, check_virtualization, headroom, size_of,
};
use crate::backend::{
    BackendError, Capture, ComputerBackend, ComputerInfo, Digests, FreshSource, FreshSpec, disk_id,
};

const HOME: &str = "/home";
const EXT4: &str = "ext4";
const ROOT: &str = "/";
const UNVERIFIED: &str = "the saved system is missing, has changed or could not be verified";
const UNSAFE_MOUNTS: &str = "the computer's disk layout does not match the saved system";
const WRONG_SETTINGS: &str = "the computer did not start with the requested settings";

impl MicrosandboxBackend {
    pub(super) async fn local_digests(&self) -> Result<Digests, BackendError> {
        let images = Image::list_local(&self.context)
            .await
            .map_err(template_error)?
            .iter()
            .filter_map(|image| image.manifest_digest().map(str::to_owned))
            .collect();
        Ok(Digests { images })
    }

    pub(super) async fn archive(
        &self,
        capture: &Capture,
        path: &Path,
        images: &[String],
    ) -> Result<(), BackendError> {
        let checkpoint = self.checked_capture(capture).await?;
        let manifest = checkpoint.manifest().await.map_err(template_error)?;
        let bundled = !images.contains(&manifest.image.manifest_digest);
        Box::pin(checkpoint.save_with(path, |options| {
            if bundled {
                options.with_image()
            } else {
                options
            }
        }))
        .await
        .map_err(template_error)
    }

    pub(super) async fn unarchive(
        &self,
        capture: &Capture,
        path: &Path,
        limit: u64,
    ) -> Result<(), BackendError> {
        disk_id(&capture.group)?;
        Box::pin(self.context.snapshots().load_with(
            &capture.group,
            &[path.to_owned()],
            |options| options.maximum_disk_bytes(limit),
        ))
        .await
        .map_err(template_error)?;
        self.validate_capture(capture).await
    }

    pub(super) async fn discard_group(&self, id: &str) -> Result<(), BackendError> {
        disk_id(id)?;
        if !group_missing(&self.context.snapshots_dir(), id) {
            self.context
                .snapshots()
                .get(id)
                .await
                .map_err(template_error)?
                .remove()
                .await
                .map_err(template_error)?;
        }
        Ok(())
    }

    pub(super) async fn verify_attachment(
        &self,
        name: &str,
        home: &str,
        stopping: Option<ComputerId>,
    ) -> Result<(), BackendError> {
        let expected = self.homes.existing(home)?;
        let (saved, active) = self.configs(name).await.map_err(redact)?;
        for config in [Some(saved), active].into_iter().flatten() {
            if matches!(home_mount(&config), Ok(Some(path)) if path == expected) {
                continue;
            }
            let id = stopping.ok_or_else(unsafe_mounts)?;
            let devices = NodeDevices::existing(&self.context.config().home(), id)?;
            if config.spec.vsock.routes.is_empty() {
                devices.verify_disks_only(&config, Some(&expected))?;
            } else {
                devices.verify(&config, Some(&expected))?;
            }
        }
        Ok(())
    }

    pub(super) async fn capture_stopped(
        &self,
        name: &str,
        group: &str,
    ) -> Result<Capture, BackendError> {
        disk_id(group)?;
        let sandbox = self.sandboxes.get(name).await.map_err(template_error)?;
        if !matches!(
            sandbox.status().await.map_err(template_error)?,
            SandboxStatus::Stopped
        ) {
            return Err(BackendError::StillRunning(name.into()));
        }
        let (config, _) = self.configs(name).await.map_err(redact)?;
        if let Some(path) = home_mount(&config)? {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .ok_or_else(unsafe_mounts)?;
            if self.homes.existing(id)? != path {
                return Err(unsafe_mounts());
            }
        }
        let created = sandbox
            .snapshot_with(group, |capture| capture.record_integrity())
            .await
            .map_err(template_error)?;
        let capture = Capture {
            group: group.into(),
            digest: created.checkpoint.digest().into(),
        };
        self.validate_capture(&capture).await?;
        Ok(capture)
    }

    async fn open_capture(
        &self,
        id: &str,
        expected: Option<&str>,
    ) -> Result<Option<(Snapshot, Checkpoint)>, BackendError> {
        disk_id(id)?;
        let group = match self.context.snapshots().get(id).await {
            Ok(group) => group,
            Err(MicrosandboxError::Io(error))
                if error.kind() == ErrorKind::NotFound
                    && group_missing(&self.context.snapshots_dir(), id) =>
            {
                return Ok(None);
            }
            Err(_) => return Err(unverified()),
        };
        let mut members = group.checkpoints().await.map_err(|_| unverified())?;
        let checkpoint = members.pop().ok_or_else(unverified)?;
        if !members.is_empty()
            || expected.is_some_and(|digest| checkpoint.digest() != digest)
            || !matches!(checkpoint.state_kind(), SnapshotStateKind::File)
        {
            return Err(unverified());
        }
        let report = checkpoint.verify().await.map_err(|_| unverified())?;
        if report.digest != checkpoint.digest()
            || !matches!(report.coverage, SnapshotVerifyCoverage::Complete)
        {
            return Err(unverified());
        }
        Ok(Some((group, checkpoint)))
    }

    pub(super) async fn checked_capture(
        &self,
        capture: &Capture,
    ) -> Result<Checkpoint, BackendError> {
        self.open_capture(&capture.group, Some(&capture.digest))
            .await?
            .map(|(_, checkpoint)| checkpoint)
            .ok_or_else(unverified)
    }

    pub(super) async fn recover_stopped(
        &self,
        name: &str,
        id: &str,
    ) -> Result<Option<Capture>, BackendError> {
        let Some((group, checkpoint)) = self.open_capture(id, None).await? else {
            return Ok(None);
        };
        let info = group.inspect().await.map_err(|_| unverified())?;
        let source = info.source.ok_or_else(unverified)?;
        let manifest = checkpoint.manifest().await.map_err(|_| unverified())?;
        if info.name != id
            || info.checkpoint_count != 1
            || info.head.as_ref().map(|head| head.as_str()) != Some(checkpoint.id())
            || source.status != SnapshotSourceStatus::Available
            || source.recorded_name != name
            || source.current_name.as_deref() != Some(name)
            || manifest.capture.source_lineage.as_deref() != Some(name)
        {
            return Err(unverified());
        }
        Ok(Some(Capture {
            group: id.into(),
            digest: checkpoint.digest().into(),
        }))
    }

    pub(super) async fn delete_capture(&self, capture: &Capture) -> Result<(), BackendError> {
        let Some((group, checkpoint)) = self
            .open_capture(&capture.group, Some(&capture.digest))
            .await?
        else {
            return Ok(());
        };
        let result = group.remove().await.map_err(|_| {
            BackendError::Runtime(
                "cannot delete the saved system; check for dependent versions".into(),
            )
        })?;
        if !matches!(result.removed.as_slice(), [id] if id.as_str() == checkpoint.id()) {
            return Err(unverified());
        }
        Ok(())
    }

    async fn fresh_builder(
        &self,
        spec: &FreshSpec,
        home: Option<&Path>,
    ) -> Result<SandboxBuilder, BackendError> {
        let builder = self.sandboxes.builder(&spec.name);
        match &spec.source {
            FreshSource::Draft { image } => {
                let path = home.ok_or_else(unsafe_mounts)?;
                Ok(builder
                    .image(image.as_str())
                    .volume(HOME, |mount| mount.disk(path).fstype(EXT4)))
            }
            FreshSource::Capture(capture) => {
                let checkpoint = self.checked_capture(capture).await?;
                let manifest = checkpoint.manifest().await.map_err(|_| unverified())?;
                // A capture lists the mounts of the computer's last run, so its node disks stay
                // listed after they are detached. The new computer starts without them.
                let recorded = manifest.external_mounts().map_err(|_| unverified())?;
                let (node, mounts): (Vec<_>, Vec<_>) =
                    recorded.into_iter().partition(|guest| is_node_mount(guest));
                let builder = builder
                    .override_snapshot_member(&checkpoint)
                    .snapshot_launch_options(false, false)
                    .snapshot_resource_options(!node.is_empty(), false, None);
                match (mounts.as_slice(), home) {
                    ([], None) => Ok(builder),
                    ([guest], Some(path)) if guest == HOME => {
                        Ok(builder.snapshot_volume(HOME, |mount| mount.disk(path).fstype(EXT4)))
                    }
                    _ => Err(unsafe_mounts()),
                }
            }
        }
    }

    pub(super) async fn launch_fresh(
        &self,
        spec: &FreshSpec,
    ) -> Result<ComputerInfo, BackendError> {
        if !self.supports_templates() {
            return Err(BackendError::Invalid(
                "the runtime needs network policy support".into(),
            ));
        }
        check_virtualization()?;
        let cpus = spec.validate()?;
        let home = spec
            .home
            .as_deref()
            .map(|id| self.homes.existing(id))
            .transpose()?;
        let (max_cpus, max_memory_mib) = headroom(cpus, spec.size.memory_mib);
        let policy = compile_policy(&spec.policy, spec.desktop.as_ref())?;
        let builder = self
            .fresh_builder(spec, home.as_deref())
            .await?
            .root_disk(spec.size.disk_gib * MIB_PER_GIB)
            .cpus(cpus)
            .max_cpus(max_cpus)
            .memory(spec.size.memory_mib)
            .max_memory(max_memory_mib)
            .workdir(ROOT)
            .pull_policy(PullPolicy::Never);
        let mut builder = with_policy(builder, policy.clone());
        let devices = match spec.node {
            Some((id, transport)) => NodeDevices::provision(&self.context.config().home(), id)
                .await
                .map(|devices| (devices, transport)),
            None => None,
        };
        if let Some((devices, transport)) = &devices {
            builder = devices.attach(builder, *transport);
        }
        if let Some(port) = &spec.desktop {
            builder = builder.port(port.host, port.guest);
        }
        if let Some(limit) = spec.max_duration {
            builder = builder.max_duration(limit);
        }
        let sandbox = builder.create_detached().await.map_err(template_error)?;
        let outcome = async {
            let record = self
                .policy_record(&spec.name, spec.desktop.as_ref(), Some(&policy))
                .await
                .map_err(|_| wrong_settings())?;
            if record.status_snapshot() != SandboxStatus::Running {
                return Err(wrong_settings());
            }
            let saved = record.config().map_err(|_| wrong_settings())?;
            let active = record.active_config().map_err(|_| wrong_settings())?;
            for config in [saved, active.ok_or_else(wrong_settings)?] {
                if let Some((devices, transport)) = &devices {
                    devices.verify_over(*transport, &config, home.as_deref())?;
                } else if home_mount(&config)? != home.as_deref() {
                    return Err(wrong_settings());
                }
                if size_of(&config) != spec.size
                    || config.spec.lifecycle.max_duration_secs
                        != spec.max_duration.map(|limit| limit.as_secs())
                    || config.spec.network.strict
                {
                    return Err(wrong_settings());
                }
            }
            self.info_of(&sandbox).await.map_err(redact)
        }
        .await;
        if outcome.is_err() {
            sandbox.stop().await.map_err(template_error)?;
        }
        outcome
    }
}

fn group_missing(store: &Path, id: &str) -> bool {
    match fs::symlink_metadata(store) {
        Ok(metadata) if metadata.is_dir() => {
            matches!(fs::symlink_metadata(store.join(id)), Err(error) if error.kind() == ErrorKind::NotFound)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            store.parent().is_some_and(Path::is_dir)
        }
        _ => false,
    }
}

pub(super) fn home_mount(config: &SandboxConfig) -> Result<Option<&Path>, BackendError> {
    if !config.spec.vsock.routes.is_empty() {
        return Err(unsafe_mounts());
    }
    match config.spec.mounts.as_slice() {
        [] => Ok(None),
        [
            VolumeMount::DiskImage {
                host,
                guest,
                fstype: Some(fstype),
                ..
            },
        ] if guest == HOME && fstype == EXT4 => Ok(Some(host)),
        _ => Err(unsafe_mounts()),
    }
}

fn wrong_settings() -> BackendError {
    BackendError::Runtime(WRONG_SETTINGS.into())
}

fn unsafe_mounts() -> BackendError {
    BackendError::Invalid(UNSAFE_MOUNTS.into())
}

fn unverified() -> BackendError {
    BackendError::Runtime(UNVERIFIED.into())
}

fn template_error(error: MicrosandboxError) -> BackendError {
    redact(backend_error(error))
}

fn redact(error: BackendError) -> BackendError {
    match error {
        BackendError::Runtime(_) => BackendError::Runtime(
            "the runtime could not prepare the computer's disks or settings".into(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use microsandbox::sandbox::{SandboxConfig, VsockRouteSpec, VsockSocketType};
    use tempfile::TempDir;

    use super::{group_missing, home_mount};
    use crate::microsandbox::node::NODE_PORT;

    const GROUP: &str = "system-1";

    #[test]
    fn a_private_route_alone_prevents_capture() {
        let mut config = SandboxConfig::default();
        config.spec.vsock.routes.push(VsockRouteSpec {
            host_socket: GROUP.into(),
            port: NODE_PORT,
            socket_type: VsockSocketType::Stream,
        });
        assert!(home_mount(&config).is_err());
    }

    #[test]
    fn incomplete_snapshot_or_dangling_link_is_not_an_absent_group() {
        let home = TempDir::new().unwrap();
        let store = home.path().join("snapshots");
        let group = store.join(GROUP);
        assert!(group_missing(&store, GROUP));
        fs::create_dir(&store).unwrap();
        assert!(group_missing(&store, GROUP));
        fs::create_dir(&group).unwrap();
        assert!(!group_missing(&store, GROUP));
        fs::remove_dir(&group).unwrap();
        symlink(home.path().join("missing"), &group).unwrap();
        assert!(!group_missing(&store, GROUP));
    }
}
