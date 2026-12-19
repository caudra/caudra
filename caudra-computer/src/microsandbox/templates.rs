use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use microsandbox::sandbox::{
    NetworkPolicy, PortProtocol, PullPolicy, SandboxBuilder, SandboxConfig, SandboxStatus,
    VolumeMount,
};
use microsandbox::snapshot::SnapshotVerifyCoverage;
use microsandbox::{
    Checkpoint, Context, MicrosandboxError, Snapshot, SnapshotSourceStatus, SnapshotStateKind,
};

use super::{MIB_PER_GIB, MicrosandboxBackend, PUBLISHED_HOST, backend_error, headroom, size_of};
use crate::backend::{
    BackendError, Capture, ComputerBackend, ComputerInfo, FreshSource, FreshSpec, PublishedPort,
    disk_id,
};

const HOME: &str = "/home";
const EXT4: &str = "ext4";
const ROOT: &str = "/";
const DESKTOP_SOURCE: &str = "127.0.0.1/32";
const UNVERIFIED: &str = "the saved system is missing, has changed or could not be verified";
const UNSAFE_MOUNTS: &str = "the computer's disk layout does not match the saved system";
const WRONG_SETTINGS: &str = "the computer did not start with the requested settings";

impl MicrosandboxBackend {
    pub(super) async fn verify_attachment(
        &self,
        name: &str,
        home: &str,
    ) -> Result<(), BackendError> {
        let expected = self.homes.existing(home)?;
        let (saved, active) = self.configs(name).await.map_err(redact)?;
        for config in [Some(saved), active].into_iter().flatten() {
            if home_mount(&config)? != Some(expected.as_path()) {
                return Err(unsafe_mounts());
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
                let mounts = manifest.external_mounts().map_err(|_| unverified())?;
                let builder = builder
                    .override_snapshot_member(&checkpoint)
                    .snapshot_launch_options(false, false)
                    .snapshot_resource_options(false, false, None);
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
        let cpus = spec.validate()?;
        let home = spec
            .home
            .as_deref()
            .map(|id| self.homes.existing(id))
            .transpose()?;
        let (max_cpus, max_memory_mib) = headroom(cpus, spec.size.memory_mib);
        let policy = offline(spec.desktop.as_ref())?;
        let mut builder = self
            .fresh_builder(spec, home.as_deref())
            .await?
            .root_disk(spec.size.disk_gib * MIB_PER_GIB)
            .cpus(cpus)
            .max_cpus(max_cpus)
            .memory(spec.size.memory_mib)
            .max_memory(max_memory_mib)
            .workdir(ROOT)
            .pull_policy(PullPolicy::Never)
            .network(|net| net.policy(policy.clone()).tls(|tls| tls.enabled(false)));
        if let Some(port) = &spec.desktop {
            builder = builder.port(port.host, port.guest);
        }
        if let Some(limit) = spec.max_duration {
            builder = builder.max_duration(limit);
        }
        let sandbox = builder.create_detached().await.map_err(template_error)?;
        let outcome = async {
            let (saved, active) = self.configs(&spec.name).await.map_err(redact)?;
            for config in [saved, active.ok_or_else(wrong_settings)?] {
                if size_of(&config) != spec.size
                    || home_mount(&config)? != home.as_deref()
                    || config.spec.lifecycle.max_duration_secs
                        != spec.max_duration.map(|limit| limit.as_secs())
                    || !offline_settings(&config, &policy, spec.desktop.as_ref())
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

fn home_mount(config: &SandboxConfig) -> Result<Option<&Path>, BackendError> {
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

fn offline(desktop: Option<&PublishedPort>) -> Result<NetworkPolicy, BackendError> {
    let Some(port) = desktop else {
        return Ok(NetworkPolicy::none());
    };
    NetworkPolicy::builder()
        .default_deny()
        .ingress(|rule| rule.tcp().port(port.guest).allow().cidr(DESKTOP_SOURCE))
        .build()
        .map_err(|_| wrong_settings())
}

fn offline_settings(
    config: &SandboxConfig,
    policy: &NetworkPolicy,
    desktop: Option<&PublishedPort>,
) -> bool {
    let network = &config.spec.network;
    let ports = match (network.ports.as_slice(), desktop) {
        ([], None) => true,
        ([actual], Some(port)) => {
            actual.host_bind == PUBLISHED_HOST
                && actual.protocol == PortProtocol::Tcp
                && actual.host_port == port.host
                && actual.guest_port == port.guest
        }
        _ => false,
    };
    ports
        && network.enabled
        && network.tls.as_ref().is_none_or(|tls| !tls.enabled)
        && serde_json::to_value(policy).is_ok_and(|expected| {
            serde_json::to_value(&network.policy).is_ok_and(|actual| actual == expected)
        })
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

    use microsandbox::sandbox::NetworkAction;
    use serde_json::{json, to_value};
    use tempfile::TempDir;

    use super::{DESKTOP_SOURCE, group_missing, offline};
    use crate::backend::PublishedPort;

    const PORT: PublishedPort = PublishedPort {
        host: 23456,
        guest: 5901,
    };
    const GROUP: &str = "system-1";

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

    #[test]
    fn only_desktop_tcp_ingress_from_localhost_is_allowed() {
        let terminal = offline(None).unwrap();
        assert!(terminal.rules.is_empty());
        assert_eq!(terminal.default_ingress, NetworkAction::Deny);
        assert_eq!(terminal.default_egress, NetworkAction::Deny);
        let desktop = offline(Some(&PORT)).unwrap();
        assert_eq!(desktop.default_ingress, NetworkAction::Deny);
        assert_eq!(desktop.default_egress, NetworkAction::Deny);
        assert_eq!(
            to_value(desktop.rules).unwrap(),
            json!([{
                "action": "allow", "direction": "ingress", "protocols": ["tcp"],
                "ports": [{ "start": PORT.guest, "end": PORT.guest }],
                "destination": { "cidr": DESKTOP_SOURCE }
            }])
        );
    }
}
