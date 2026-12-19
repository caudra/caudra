use std::collections::BTreeMap;
use std::mem;
use std::path::Path;
use std::time::Instant;

use caudra_config::computers::ComputerNetwork;

use super::{DISK_ONLY_GROWS, FAILED_CREATE, FakeBackend, FakeComputer, FakeFile, FakeState};
use crate::backend::{
    BackendError, Capture, ComputerInfo, ComputerState, CreateSpec, FreshSource, FreshSpec, disk_id,
};

const HOME: &str = "/home";
const SHARED_MEMORY: &str = "/dev/shm";
const MISSING_HOME: &str = "the private home disk is missing";
const HOME_IN_USE: &str = "another computer uses this home disk";

type Files = BTreeMap<String, FakeFile>;

pub(super) struct FakeCapture {
    digest: String,
    source: Option<String>,
    disk_gib: u32,
    image: String,
    separate_home: bool,
    files: Files,
}

impl FakeBackend {
    pub fn launches(&self) -> Vec<FreshSpec> {
        self.state().launches.clone()
    }
}

impl FakeState {
    pub(super) fn capture(&mut self, name: &str, group: &str) -> Result<Capture, BackendError> {
        disk_id(group)?;
        let computer = self
            .computers
            .get(name)
            .ok_or_else(|| BackendError::NotFound(name.into()))?;
        if computer.state != ComputerState::Stopped {
            return Err(BackendError::StillRunning(name.into()));
        }
        if self.captures.contains_key(group) {
            return Err(BackendError::Invalid("the capture already exists".into()));
        }
        self.next_capture += 1;
        let digest = format!("sha256:{:064x}", self.next_capture);
        let separate_home = computer.home.is_some();
        let mut files = computer.files.clone();
        files.retain(|path, _| {
            let path = Path::new(path);
            !(path.starts_with(SHARED_MEMORY) || separate_home && path.starts_with(HOME))
        });
        self.captures.insert(
            group.into(),
            FakeCapture {
                digest: digest.clone(),
                source: Some(name.into()),
                disk_gib: computer.spec.disk_gib,
                image: computer.spec.image.clone(),
                separate_home,
                files,
            },
        );
        Ok(Capture {
            group: group.into(),
            digest,
        })
    }

    pub(super) fn recover_capture(
        &self,
        name: &str,
        group: &str,
    ) -> Result<Option<Capture>, BackendError> {
        disk_id(group)?;
        let Some(saved) = self.captures.get(group) else {
            return Ok(None);
        };
        if saved.source.as_deref() != Some(name) {
            return Err(BackendError::Runtime(
                "the saved system does not belong to this computer".into(),
            ));
        }
        Ok(Some(Capture {
            group: group.into(),
            digest: saved.digest.clone(),
        }))
    }

    pub(super) fn remove_capture(&mut self, capture: &Capture) -> Result<(), BackendError> {
        disk_id(&capture.group)?;
        if self.captures.contains_key(&capture.group) {
            self.checked_capture(capture)?;
            self.captures.remove(&capture.group);
        }
        Ok(())
    }

    pub(super) fn checked_capture(&self, capture: &Capture) -> Result<&FakeCapture, BackendError> {
        self.captures
            .get(&capture.group)
            .filter(|saved| saved.digest == capture.digest)
            .ok_or_else(|| {
                BackendError::Runtime("the saved system is missing or has changed".into())
            })
    }

    pub(super) fn install_home(&mut self, id: &str, files: Files) -> Result<(), BackendError> {
        disk_id(id)?;
        if self.homes.contains_key(id) {
            return Err(BackendError::Invalid("the home disk already exists".into()));
        }
        self.homes.insert(id.into(), files);
        Ok(())
    }

    fn attached(&self, id: &str) -> Option<&FakeComputer> {
        self.computers
            .values()
            .find(|computer| computer.home.as_deref() == Some(id))
    }

    pub(super) fn copy_home(&mut self, source: &str, target: &str) -> Result<(), BackendError> {
        let files = match self.attached(source) {
            Some(computer) if computer.state.is_up() => {
                return Err(BackendError::StillRunning(computer.spec.name.clone()));
            }
            Some(computer) => home_files(computer),
            None => self.homes.get(source).ok_or_else(missing_home)?.clone(),
        };
        self.install_home(target, files)
    }

    pub(super) fn remove_home(&mut self, id: &str) -> Result<(), BackendError> {
        disk_id(id)?;
        if self.attached(id).is_some() {
            return Err(BackendError::Invalid(HOME_IN_USE.into()));
        }
        self.homes.remove(id);
        Ok(())
    }

    pub(super) fn forget(&mut self, name: &str) {
        if let Some(mut computer) = self.computers.remove(name) {
            for capture in self.captures.values_mut() {
                if capture.source.as_deref() == Some(name) {
                    capture.source = None;
                }
            }
            computer.end_jobs();
            if let Some(id) = &computer.home {
                self.homes.insert(id.clone(), home_files(&computer));
            }
        }
    }

    pub(super) fn launch(&mut self, spec: &FreshSpec) -> Result<ComputerInfo, BackendError> {
        let cpus = spec.validate()?;
        self.launches.push(spec.clone());
        if mem::take(&mut self.fail_next_create) {
            return Err(BackendError::Runtime(FAILED_CREATE.into()));
        }
        if self.computers.contains_key(&spec.name) {
            return Err(BackendError::AlreadyExists(spec.name.clone()));
        }
        let (image, mut files) = match &spec.source {
            FreshSource::Draft { image } => {
                let digest = image.rsplit_once('@').map(|(_, digest)| digest);
                if !self
                    .images
                    .values()
                    .any(|info| info.digest.as_deref() == digest)
                {
                    return Err(BackendError::ImageNotFound(image.clone()));
                }
                (image.clone(), Files::new())
            }
            FreshSource::Capture(capture) => {
                let saved = self.checked_capture(capture)?;
                if saved.separate_home != spec.home.is_some() {
                    return Err(BackendError::Invalid(
                        "the home disk does not match the saved system".into(),
                    ));
                }
                if spec.size.disk_gib < saved.disk_gib {
                    return Err(BackendError::Invalid(DISK_ONLY_GROWS.into()));
                }
                (saved.image.clone(), saved.files.clone())
            }
        };
        if let Some(id) = &spec.home {
            if self.attached(id).is_some() {
                return Err(BackendError::Invalid(HOME_IN_USE.into()));
            }
            files.extend(self.homes.get(id).ok_or_else(missing_home)?.clone());
        }
        let expires = spec
            .max_duration
            .map(|limit| {
                Instant::now()
                    .checked_add(limit)
                    .ok_or_else(|| BackendError::Invalid("the lifetime is too long".into()))
            })
            .transpose()?;
        let mut computer = FakeComputer {
            state: ComputerState::Stopped,
            booted: None,
            home: spec.home.clone(),
            expires,
            spec: CreateSpec {
                name: spec.name.clone(),
                image,
                cpus,
                memory_mib: spec.size.memory_mib,
                disk_gib: spec.size.disk_gib,
                network: ComputerNetwork::None,
                ports: spec.desktop.clone().into_iter().collect(),
                env: Vec::new(),
                files: Vec::new(),
            },
            files,
            jobs: BTreeMap::new(),
        };
        computer.boot()?;
        let info = computer.info(&spec.name);
        self.computers.insert(spec.name.clone(), computer);
        Ok(info)
    }
}

fn home_files(computer: &FakeComputer) -> Files {
    computer
        .files
        .iter()
        .filter(|(path, _)| Path::new(path).starts_with(HOME))
        .map(|(path, file)| (path.clone(), file.clone()))
        .collect()
}

fn missing_home() -> BackendError {
    BackendError::Runtime(MISSING_HOME.into())
}

#[cfg(test)]
mod tests {
    use caudra_config::computers::ComputerNetwork;
    use test_case::test_case;

    use super::FakeBackend;
    use crate::backend::{
        BackendError, Cancel, Command, ComputerBackend, CreateSpec, ExecSpec, FileRead,
        FreshSource, FreshSpec, ImageInfo, ProcessSpec, PublishedPort, Size, collect, pinned_image,
    };
    use crate::fake::{CannedExec, PREPARE_HOME};

    const SOURCE: &str = "draft";
    const TARGET: &str = "child";
    const GROUP: &str = "system-1";
    const IMAGE: &str = "ubuntu:local";
    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const PRIVATE: &str = "/home/ubuntu/data";
    const SYSTEM: &str = "/etc/version";
    const VOLATILE: &str = "/dev/shm/key";
    const FIRST: &[u8] = b"first";
    const CHANGED: &[u8] = b"changed";
    const READ: FileRead = FileRead {
        offset: 0,
        length: 64,
        max_size: None,
    };

    fn draft() -> FreshSpec {
        FreshSpec {
            name: SOURCE.into(),
            source: FreshSource::Draft {
                image: pinned_image(IMAGE, DIGEST).unwrap(),
            },
            size: Size {
                cpus: 2,
                memory_mib: 2048,
                disk_gib: 16,
            },
            home: Some(SOURCE.into()),
            desktop: Some(PublishedPort {
                host: 23456,
                guest: 5901,
            }),
            max_duration: None,
        }
    }

    #[test_case("new"; "new_home")]
    #[test_case("existing"; "existing_home")]
    #[tokio::test]
    async fn private_boot_needs_a_local_pin_and_respects_exec_overrides(
        mode: &str,
    ) -> Result<(), BackendError> {
        let backend = FakeBackend::new();
        backend.create_home(SOURCE, 1).await?;
        backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(DIGEST.replace('f', "b")),
                ..ImageInfo::default()
            },
        );
        assert!(matches!(
            backend.launch(&draft()).await,
            Err(BackendError::ImageNotFound(_))
        ));
        backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(DIGEST.into()),
                ..ImageInfo::default()
            },
        );
        backend.launch(&draft()).await?;
        let setup = ExecSpec {
            command: Command::Argv(
                ["/bin/sh", "-ec", PREPARE_HOME, "caudra-home", mode]
                    .map(str::to_owned)
                    .into(),
            ),
            process: ProcessSpec::default(),
            timeout: None,
        };
        let mut run = backend.exec(SOURCE, &setup).await?;
        assert_eq!(collect(run.as_mut()).await?.code, 0);
        backend.on_exec(
            setup.command.clone(),
            CannedExec {
                code: 1,
                ..CannedExec::default()
            },
        );
        let mut run = backend.exec(SOURCE, &setup).await?;
        assert_eq!(collect(run.as_mut()).await?.code, 1);
        Ok(())
    }

    #[test_case(true; "copied_home")]
    #[test_case(false; "new_home")]
    #[tokio::test]
    async fn stopped_capture_resets_root_but_not_private_home(
        copy: bool,
    ) -> Result<(), BackendError> {
        let backend = FakeBackend::new();
        backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(DIGEST.into()),
                ..ImageInfo::default()
            },
        );
        backend.create_home(SOURCE, 1).await?;
        backend.launch(&draft()).await?;
        for path in [PRIVATE, SYSTEM, VOLATILE] {
            backend.write_file(SOURCE, path, FIRST).await?;
        }
        assert!(backend.capture(SOURCE, GROUP).await.is_err());
        assert!(backend.copy_home(SOURCE, TARGET).await.is_err());
        backend.stop(SOURCE).await?;
        let capture = backend.capture(SOURCE, GROUP).await?;
        assert!(backend.capture(SOURCE, GROUP).await.is_err());
        if copy {
            backend.copy_home(SOURCE, TARGET).await?;
        } else {
            backend.create_home(TARGET, 1).await?;
        }
        assert!(backend.copy_home(SOURCE, TARGET).await.is_err());
        let child = FreshSpec {
            name: TARGET.into(),
            source: FreshSource::Capture(capture.clone()),
            home: Some(TARGET.into()),
            desktop: None,
            ..draft()
        };
        backend.remove(SOURCE).await?;
        backend.remove_home(SOURCE).await?;
        backend.remove_home(SOURCE).await?;
        assert!(backend.remove_home("../draft").await.is_err());
        backend.launch(&child).await?;
        backend.verify_home(TARGET, TARGET).await?;
        assert!(backend.verify_home(TARGET, SOURCE).await.is_err());
        assert!(backend.ports_of(TARGET).is_empty());
        assert!(backend.read_file(TARGET, VOLATILE, READ).await.is_err());
        assert_eq!(backend.read_file(TARGET, PRIVATE, READ).await.is_ok(), copy);
        for path in [PRIVATE, SYSTEM] {
            backend.write_file(TARGET, path, CHANGED).await?;
        }
        backend.stop(TARGET).await?;
        backend.verify_home(TARGET, TARGET).await?;
        assert!(backend.verify_home(TARGET, SOURCE).await.is_err());
        backend.remove(TARGET).await?;
        backend.launch(&child).await?;
        assert_eq!(backend.read_file(TARGET, SYSTEM, READ).await?.bytes, FIRST);
        assert_eq!(
            backend.read_file(TARGET, PRIVATE, READ).await?.bytes,
            CHANGED
        );
        Ok(())
    }

    #[tokio::test]
    async fn recovery_requires_the_original_source_and_allows_retrying_deletion()
    -> Result<(), BackendError> {
        let backend = FakeBackend::new();
        backend.add_image(
            IMAGE,
            ImageInfo {
                digest: Some(DIGEST.into()),
                ..ImageInfo::default()
            },
        );
        backend.create_home(SOURCE, 1).await?;
        backend.launch(&draft()).await?;
        backend.stop(SOURCE).await?;
        assert_eq!(backend.recover_capture(SOURCE, GROUP).await?, None);
        assert!(backend.recover_capture(SOURCE, "../escape").await.is_err());
        let saved = backend.capture(SOURCE, GROUP).await?;
        assert!(backend.recover_capture(TARGET, GROUP).await.is_err());
        assert_eq!(
            backend.recover_capture(SOURCE, GROUP).await?,
            Some(saved.clone())
        );
        backend.remove(SOURCE).await?;
        assert!(backend.recover_capture(SOURCE, GROUP).await.is_err());
        backend.launch(&draft()).await?;
        backend.stop(SOURCE).await?;
        assert!(backend.recover_capture(SOURCE, GROUP).await.is_err());
        backend.validate_capture(&saved).await?;
        backend.remove_capture(&saved).await?;
        backend.remove_capture(&saved).await?;
        assert_eq!(backend.recover_capture(SOURCE, GROUP).await?, None);
        assert!(backend.validate_capture(&saved).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn clone_rejects_replaced_capture_and_outlives_the_source() -> Result<(), BackendError> {
        let backend = FakeBackend::new();
        let spec = draft();
        let request = CreateSpec {
            name: SOURCE.into(),
            image: IMAGE.into(),
            cpus: spec.validate()?,
            memory_mib: spec.size.memory_mib,
            disk_gib: spec.size.disk_gib,
            network: ComputerNetwork::None,
            ports: vec![],
            env: vec![],
            files: vec![],
        };
        backend.create(&request, &|_| {}, &Cancel::never()).await?;
        backend.write_file(SOURCE, PRIVATE, FIRST).await?;
        backend.stop(SOURCE).await?;
        let stale = backend.capture(SOURCE, GROUP).await?;
        backend.remove_capture(&stale).await?;
        let current = backend.capture(SOURCE, GROUP).await?;
        backend.remove(SOURCE).await?;
        assert!(backend.validate_capture(&stale).await.is_err());
        assert!(backend.remove_capture(&stale).await.is_err());
        let mut child = FreshSpec {
            name: TARGET.into(),
            home: None,
            source: FreshSource::Capture(stale),
            ..spec
        };
        assert!(backend.launch(&child).await.is_err());
        child.source = FreshSource::Capture(current.clone());
        backend.launch(&child).await?;
        backend.remove_capture(&current).await?;
        assert_eq!(backend.read_file(TARGET, PRIVATE, READ).await?.bytes, FIRST);
        Ok(())
    }
}
