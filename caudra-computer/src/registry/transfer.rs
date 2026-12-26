//! A transfer owns its staging files and imported disks until registration takes them over.

mod independent;
mod mirrors;
pub(super) use mirrors::making_independent;
pub use mirrors::{MirrorAction, Published};

pub use independent::{
    Candidate, ENROLLED, ExportClaim, FirewallBinding, FirewallMapping, FirewallOrigin, HubCopy,
    Review,
};
pub(super) use independent::{destination, fenced};

use std::collections::{BTreeMap, HashMap};
use std::env::consts::ARCH;
use std::fmt::{Display, Write as _};
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Read, Write};
use std::ops::Range;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use caudra_storage::computers::{ComputerKind, SystemState, TemplateSystem};
use caudra_storage::id::ComputerId;
use futures_util::{Stream, StreamExt};
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::fs::{File as AsyncFile, remove_dir_all};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

use super::templates::SystemDisk;
use super::{Computers, RegistryError, TRANSFER_PROTOCOL, decode, runtime};
use crate::backend::{BackendError, Capture, Digests, Usage};
use crate::catalog::oci_arch;

const JOURNAL_VERSION: u32 = 3;
const JOURNAL: &str = "journal.json";
const GROUP_PREFIX: &str = "transfer-";
const EXPIRY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long an abort waits for a stopped upload or capture to let go of its stage.
const ABORT_WAIT: Duration = Duration::from_secs(10);
const PRIVATE_DIRECTORY: u32 = 0o700;
const PRIVATE_FILE: u32 = 0o600;
const OTHER_ACCESS: u32 = 0o077;
const GIB: u64 = 1 << 30;
const BLOCK: usize = 128 * 1024;
const ROOT: &str = "root.msb";
const HOME: &str = "home.sparse";
const SHA256_LEN: usize = 64;
const INVALID: &str = "the transfer manifest is invalid";
const MISSING: &str = "this transfer or part does not exist";
const BUSY: &str = "this transfer is in use";
const OFFSET: &str = "the upload range does not match the received bytes or the part size";
pub(super) const MISMATCH: &str = "the received file does not match its SHA-256 digest";
const PROTOCOL: &str = "update Caudra on this machine to transfer computers";
const NOT_PRIVATE: &str = "the transfer directory is not private";
const NOT_PUBLISHED: &str = "choose a published template version";
const DISPOSABLE: &str = "Disposable computers and previews can't be moved or copied";
const OTHER_JOB: &str = "this import belongs to another transfer";
const ABORTED: &str = "the transfer was cancelled";

#[derive(Debug)]
pub enum ExportSource {
    Computer { computer: ComputerId },
    Template { template: ComputerId, version: u32 },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Inventory {
    pub protocol: u32,
    pub arch: String,
    pub free_bytes: u64,
    pub target_holds: Digests,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Independent,
    Linked,
    Draft,
    Template,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Part {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

impl Part {
    pub fn known_name(&self) -> bool {
        matches!(self.name.as_str(), ROOT | HOME)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportManifest {
    pub protocol: u32,
    pub arch: String,
    pub kind: Kind,
    pub record: Value,
    pub parts: Vec<Part>,
    pub snapshot: Option<String>,
    pub root_gib: u32,
    /// What the root disk holds once installed, at most its capacity.
    pub root_bytes: u64,
    /// The hub job the source exported for. The target registers the import only for it.
    #[serde(default)]
    pub job: Option<ComputerId>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportTicket {
    pub export: ComputerId,
    pub manifest: ExportManifest,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ImportTicket {
    pub import: ComputerId,
    pub received: BTreeMap<String, u64>,
    pub verified: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Imported {
    pub capture: Option<Capture>,
    pub home: Option<ComputerId>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Exporting,
    Exported,
    Receiving,
    Installing,
    Verified,
    Adopting,
    Adopted,
    Committed,
    Mirroring,
}

#[derive(Serialize, Deserialize)]
struct Journal {
    version: u32,
    phase: Phase,
    manifest: Option<ExportManifest>,
    job: Option<ComputerId>,
}

struct Stage {
    id: ComputerId,
    path: PathBuf,
    directory: File,
    journal: Journal,
}

/// The uploads and captures under way, by stage, so an abort can end one whose sender went
/// quiet or whose transfer was cancelled.
#[derive(Default)]
pub(super) struct Underway(Mutex<HashMap<ComputerId, Arc<watch::Sender<bool>>>>);

/// Unlists its work when the work ends.
struct Listed<'a> {
    underway: &'a Underway,
    id: ComputerId,
    stop: Arc<watch::Sender<bool>>,
}

impl Underway {
    fn map(&self) -> MutexGuard<'_, HashMap<ComputerId, Arc<watch::Sender<bool>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn list(&self, id: ComputerId, stop: Arc<watch::Sender<bool>>) -> Listed<'_> {
        self.map().insert(id, Arc::clone(&stop));
        Listed {
            underway: self,
            id,
            stop,
        }
    }

    /// Ends the work on stage `id`, if any runs, and waits until it lets go of the stage.
    async fn stop(&self, id: ComputerId) {
        let Some(stop) = self.map().get(&id).cloned() else {
            return;
        };
        stop.send_replace(true);
        if timeout(ABORT_WAIT, stop.closed()).await.is_err() {
            tracing::warn!(%id, "a cancelled transfer stage is still in use");
        }
    }
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        let mut map = self.underway.map();
        if map
            .get(&self.id)
            .is_some_and(|s| Arc::ptr_eq(s, &self.stop))
        {
            map.remove(&self.id);
        }
    }
}

fn invalid(error: impl Display) -> RegistryError {
    RegistryError::Invalid(error.to_string())
}

fn storage(error: impl Display) -> RegistryError {
    BackendError::Runtime(format!("cannot access the computer transfer: {error}")).into()
}

fn digest(text: &str) -> bool {
    text.len() == SHA256_LEN && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn sha256_hex(hash: Sha256) -> String {
    hash.finalize()
        .iter()
        .fold(String::with_capacity(SHA256_LEN), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

impl ExportManifest {
    fn part(&self, name: &str) -> Result<&Part, RegistryError> {
        self.parts
            .iter()
            .find(|part| part.known_name() && part.name == name)
            .ok_or_else(|| invalid(MISSING))
    }

    fn check(&self, available: u64, max_disk_gib: u32) -> Result<(), RegistryError> {
        if self.protocol != TRANSFER_PROTOCOL {
            return Err(invalid(PROTOCOL));
        }
        let local = oci_arch(ARCH);
        if self.arch != local {
            return Err(invalid(format!(
                "this machine runs {local}; this computer is {}",
                self.arch
            )));
        }
        let root = self.part(ROOT).ok();
        let home = self.part(HOME).ok();
        let correct = match self.kind {
            Kind::Linked => root.is_none() && home.is_some(),
            Kind::Template => root.is_some() && home.is_none(),
            Kind::Draft => root.is_some() && home.is_some(),
            Kind::Independent => root.is_some(),
        };
        let max_bytes = u64::from(max_disk_gib) * GIB;
        if !correct
            || self.parts.len() != usize::from(root.is_some()) + usize::from(home.is_some())
            || self.parts.iter().any(|part| {
                part.size == 0
                    || !digest(&part.sha256)
                    || part.sha256.bytes().any(|b| b.is_ascii_uppercase())
            })
            || self.root_gib > max_disk_gib
            || (self.root_gib != 0) != root.is_some()
            || home.is_some_and(|part| part.size > max_bytes)
            || self.snapshot.is_some() != root.is_some()
            || self
                .snapshot
                .as_ref()
                .is_some_and(|s| !s.strip_prefix("sha256:").is_some_and(digest))
        {
            return Err(invalid(INVALID));
        }
        // The uploads still exist while the SDK installs the root and Homes writes the home.
        let root = self.root_bytes.min(u64::from(self.root_gib) * GIB);
        let needed = self
            .parts
            .iter()
            .try_fold(root, |sum, part| sum.checked_add(part.size))
            .and_then(|bytes| bytes.checked_add(home.map_or(0, |part| part.size)))
            .ok_or_else(|| invalid(INVALID))?;
        if needed > available {
            return Err(invalid(format!(
                "needs {} GiB, this machine has {} GiB free",
                needed.div_ceil(GIB),
                available / GIB
            )));
        }
        Ok(())
    }
}

impl Stage {
    /// A hub that chose `id` itself can find and remove the stage after a lost reply.
    fn create(
        root: &Path,
        id: Option<ComputerId>,
        phase: Phase,
        manifest: Option<ExportManifest>,
        job: Option<ComputerId>,
    ) -> Result<Self, RegistryError> {
        let id = id.unwrap_or_else(ComputerId::generate);
        let path = root.join(id.to_string());
        DirBuilder::new()
            .mode(PRIVATE_DIRECTORY)
            .create(&path)
            .map_err(|error| {
                if error.kind() == ErrorKind::AlreadyExists {
                    invalid(BUSY)
                } else {
                    storage(error)
                }
            })?;
        let directory = lock(&path)?;
        let stage = Self {
            id,
            path,
            directory,
            journal: Journal {
                version: JOURNAL_VERSION,
                phase,
                manifest,
                job,
            },
        };
        if let Err(error) = stage.save() {
            fs::remove_dir_all(&stage.path).map_err(storage)?;
            return Err(error);
        }
        Ok(stage)
    }

    fn open(root: &Path, id: ComputerId) -> Result<Self, RegistryError> {
        let path = root.join(id.to_string());
        let directory = lock(&path)?;
        let journal: Journal =
            serde_json::from_slice(&fs::read(path.join(JOURNAL)).map_err(storage)?)
                .map_err(storage)?;
        if journal.version != JOURNAL_VERSION {
            return Err(invalid(PROTOCOL));
        }
        Ok(Self {
            id,
            path,
            directory,
            journal,
        })
    }

    fn save(&self) -> Result<(), RegistryError> {
        let mut file = NamedTempFile::new_in(&self.path).map_err(storage)?;
        file.write_all(&serde_json::to_vec(&self.journal).map_err(storage)?)
            .map_err(storage)?;
        file.as_file().sync_all().map_err(storage)?;
        file.persist(self.path.join(JOURNAL)).map_err(storage)?;
        self.directory.sync_all().map_err(storage)
    }

    fn group(&self) -> String {
        format!("{GROUP_PREFIX}{}", self.id.body())
    }

    fn owned_by(&self, job: Option<ComputerId>) -> Result<(), RegistryError> {
        if self.journal.job == job {
            Ok(())
        } else {
            Err(invalid(OTHER_JOB))
        }
    }

    fn manifest(&self) -> Result<&ExportManifest, RegistryError> {
        self.journal
            .manifest
            .as_ref()
            .ok_or_else(|| invalid(MISSING))
    }

    async fn parts(&self, home: bool, root: bool) -> Result<Vec<Part>, RegistryError> {
        let mut parts = Vec::new();
        for (name, present) in [(HOME, home), (ROOT, root)] {
            if present {
                parts.push(inspect(self.path.join(name), name.into()).await?);
            }
        }
        Ok(parts)
    }

    fn is_export(&self) -> bool {
        matches!(self.journal.phase, Phase::Exporting | Phase::Exported)
    }

    fn imported(&self) -> Result<Imported, RegistryError> {
        let manifest = self.manifest()?;
        Ok(Imported {
            capture: manifest.snapshot.as_ref().map(|digest| Capture {
                group: self.group(),
                digest: digest.clone(),
            }),
            home: manifest.part(HOME).is_ok().then_some(self.id),
        })
    }

    fn ticket(&self) -> Result<ImportTicket, RegistryError> {
        if self.is_export() {
            return Err(invalid(MISSING));
        }
        let mut received = BTreeMap::new();
        for part in &self.manifest()?.parts {
            let size = match fs::metadata(self.path.join(&part.name)) {
                Ok(metadata) => metadata.len(),
                Err(error) if error.kind() == ErrorKind::NotFound => 0,
                Err(error) => return Err(storage(error)),
            };
            received.insert(part.name.clone(), size);
        }
        Ok(ImportTicket {
            import: self.id,
            received,
            verified: matches!(self.journal.phase, Phase::Verified | Phase::Mirroring),
        })
    }
}

fn lock(path: &Path) -> Result<File, RegistryError> {
    let directory = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                invalid(MISSING)
            } else {
                storage(error)
            }
        })?;
    directory.try_lock().map_err(|_| invalid(BUSY))?;
    Ok(directory)
}

async fn inspect(path: PathBuf, name: String) -> Result<Part, RegistryError> {
    spawn_blocking(move || {
        let mut file = File::open(path).map_err(storage)?;
        file.try_lock().map_err(|_| invalid(BUSY))?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; BLOCK];
        loop {
            let n = file.read(&mut buffer).map_err(storage)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        Ok(Part {
            name,
            size: file.metadata().map_err(storage)?.len(),
            sha256: sha256_hex(hash),
        })
    })
    .await
    .map_err(storage)?
}

impl Computers {
    fn staging(&self) -> Result<PathBuf, RegistryError> {
        if !self.supports_templates() {
            return Err(invalid(PROTOCOL));
        }
        let root = self.backend.transfer_root()?;
        if let Err(error) = DirBuilder::new().mode(PRIVATE_DIRECTORY).create(&root)
            && error.kind() != ErrorKind::AlreadyExists
        {
            return Err(storage(error));
        }
        let metadata = fs::symlink_metadata(&root).map_err(storage)?;
        if !metadata.is_dir()
            || metadata.uid() != geteuid().as_raw()
            || metadata.mode() & OTHER_ACCESS != 0
        {
            return Err(invalid(NOT_PRIVATE));
        }
        Ok(root)
    }

    pub async fn transfer_inventory(&self) -> Result<Inventory, RegistryError> {
        Ok(Inventory {
            protocol: TRANSFER_PROTOCOL,
            arch: oci_arch(ARCH).into(),
            free_bytes: self.backend.free_bytes()?,
            target_holds: self.backend.digests().await?,
        })
    }

    pub async fn prepare_export(
        &self,
        source: ExportSource,
        target_holds: Digests,
    ) -> Result<ExportTicket, RegistryError> {
        self.export_for_job(source, target_holds, None, None).await
    }

    /// `stage` names the export, so a hub that lost the reply can still remove it.
    pub async fn export_for_job(
        &self,
        source: ExportSource,
        target_holds: Digests,
        job: Option<ComputerId>,
        stage: Option<ComputerId>,
    ) -> Result<ExportTicket, RegistryError> {
        // Dropped after the cleanup, so an abort waiting on it finds the stage gone.
        let stop = Arc::new(watch::Sender::new(false));
        let mut stopped = stop.subscribe();
        let mut stage = Stage::create(&self.staging()?, stage, Phase::Exporting, None, job)?;
        let _capture = self.underway.list(stage.id, stop);
        let export = async {
            match source {
                ExportSource::Computer { computer } => {
                    self.export_computer(&stage, computer, target_holds, job)
                        .await
                }
                ExportSource::Template { template, version } => {
                    self.export_template(&stage, template, version, target_holds)
                        .await
                }
            }
        };
        let exported = tokio::select! {
            exported = export => exported,
            _ = stopped.changed() => Err(invalid(ABORTED)),
        };
        let mut manifest = match exported {
            Ok(manifest) => manifest,
            Err(error) => {
                self.cleanup(&stage).await?;
                return Err(error);
            }
        };
        manifest.job = job;
        stage.journal.manifest = Some(manifest);
        stage.journal.phase = Phase::Exported;
        if let Err(error) = stage.save() {
            self.cleanup(&stage).await?;
            return Err(error);
        }
        Ok(ExportTicket {
            export: stage.id,
            manifest: stage.journal.manifest.ok_or_else(|| invalid(MISSING))?,
        })
    }

    /// The global locks cover only the checks. The computer's own operation lock, and for a
    /// job its export fence, keep it still while its disks are copied.
    async fn export_computer(
        &self,
        stage: &Stage,
        computer: ComputerId,
        target: Digests,
        job: Option<ComputerId>,
    ) -> Result<ExportManifest, RegistryError> {
        let lifecycle = self.lifecycle.lock().await;
        let removal = self.removal.read().await;
        let found = self.record_of(computer).await?;
        let (record, _lease) = self
            .lock_expected(&found.name, Some(&computer), true)
            .await?;
        let state = self.at_boot(computer, None).await?;
        if !independent::may_capture(&state, job) {
            return Err(RegistryError::Busy(found.name));
        }
        let kind = match state.kind {
            ComputerKind::Disposable => return Err(invalid(DISPOSABLE)),
            ComputerKind::Linked => Kind::Linked,
            ComputerKind::Independent => Kind::Independent,
            ComputerKind::Draft => Kind::Draft,
        };
        let linked = matches!(kind, Kind::Linked);
        let name = runtime(&record, &state);
        let settings = decode(&record)?;
        let home = settings.home_gib.map(|_| computer);
        match self.backend.info(&name).await {
            Ok(info) if info.state.is_up() => {
                return Err(RegistryError::Running(found.name));
            }
            Ok(_) => {
                if state.kind == ComputerKind::Independent {
                    self.backend
                        .prepare_node_disks(&name, computer, home.is_some(), false)
                        .await?;
                }
                if home.is_some() {
                    self.backend
                        .verify_home(&name, &computer.to_string())
                        .await?;
                }
            }
            Err(BackendError::NotFound(_)) if linked => (),
            Err(error) => return Err(error.into()),
        }
        let version = if linked {
            self.with_store(move |store| store.resolve(computer))
                .await?
                .and_then(|system| system.version)
        } else {
            None
        };
        if linked && (version.is_none() || home.is_none()) {
            return Err(invalid(INVALID));
        }
        let firewall = self.stored_firewall(computer).await?;
        let source = self.firewall_mapping(&settings, firewall.clone()).await?;
        source.check()?;
        let space = self.with_store(move |store| store.space(computer)).await?;
        drop(removal);
        drop(lifecycle);
        let record = json!({
            "computer": record, "lifecycle": state, "firewall": firewall,
            "firewall_source": source.source, "version": version, "space": space,
        });
        let capture = if linked {
            None
        } else {
            Some(self.backend.capture(&name, &stage.group()).await?)
        };
        if let Some(id) = home {
            self.backend
                .save_home(&id.to_string(), &stage.path.join(HOME))
                .await?;
        }
        let (snapshot, root_bytes) = match capture {
            Some(capture) => {
                let saved = async {
                    self.backend
                        .save_capture(&capture, &stage.path.join(ROOT), &target.images)
                        .await?;
                    self.backend.usage(Usage::Capture(&capture)).await
                }
                .await;
                self.backend.remove_capture(&capture).await?;
                (Some(capture.digest), saved?)
            }
            None => (None, 0),
        };
        Ok(ExportManifest {
            protocol: TRANSFER_PROTOCOL,
            arch: oci_arch(ARCH).into(),
            kind,
            record,
            parts: stage.parts(home.is_some(), snapshot.is_some()).await?,
            snapshot,
            root_gib: if linked { 0 } else { settings.disk_gib },
            root_bytes,
            job: None,
        })
    }

    /// Each version goes whole: a sealed version is one layer holding every change since the
    /// draft began, so no earlier version is a base it could build on.
    async fn export_template(
        &self,
        stage: &Stage,
        template: ComputerId,
        version: u32,
        target: Digests,
    ) -> Result<ExportManifest, RegistryError> {
        let removal = self.removal.read().await;
        let series = self.template(template).await?;
        let systems = self.systems(template).await?;
        let published = |s: &&TemplateSystem| s.state == SystemState::Published;
        let system = systems
            .iter()
            .filter(published)
            .find(|s| s.version == Some(version))
            .ok_or_else(|| invalid(NOT_PUBLISHED))?;
        let disk = SystemDisk::read(system)?;
        let draft = self.record_of(template).await?;
        self.backend
            .save_capture(&disk.capture, &stage.path.join(ROOT), &target.images)
            .await?;
        let root_bytes = self.backend.usage(Usage::Capture(&disk.capture)).await?;
        drop(removal);
        Ok(ExportManifest {
            protocol: TRANSFER_PROTOCOL,
            arch: oci_arch(ARCH).into(),
            kind: Kind::Template,
            record: json!({
                "template": series, "system": system, "settings": decode(&draft)?,
                "image_ref": draft.image_ref, "image_digest": draft.image_digest,
            }),
            parts: stage.parts(false, true).await?,
            snapshot: Some(disk.capture.digest),
            root_gib: disk.root_gib,
            root_bytes,
            job: None,
        })
    }

    pub fn export_part(&self, id: ComputerId, name: &str) -> Result<(File, Part), RegistryError> {
        let stage = Stage::open(&self.staging()?, id)?;
        if stage.journal.phase != Phase::Exported {
            return Err(invalid(MISSING));
        }
        let part = stage.manifest()?.part(name)?;
        Ok((
            File::open(stage.path.join(&part.name)).map_err(storage)?,
            part.clone(),
        ))
    }

    /// Only `job` may register the import later, and only when the source exported for it.
    pub async fn prepare_import(
        &self,
        manifest: ExportManifest,
        job: Option<ComputerId>,
        stage: Option<ComputerId>,
    ) -> Result<ImportTicket, RegistryError> {
        manifest.check(self.backend.free_bytes()?, self.config.max_disk_gib)?;
        if manifest.job != job {
            return Err(invalid(OTHER_JOB));
        }
        Stage::create(
            &self.staging()?,
            stage,
            Phase::Receiving,
            Some(manifest),
            job,
        )?
        .ticket()
    }

    pub fn import_status(&self, id: ComputerId) -> Result<ImportTicket, RegistryError> {
        Stage::open(&self.staging()?, id)?.ticket()
    }

    pub async fn receive_part<E: Display>(
        &self,
        id: ComputerId,
        name: &str,
        range: Range<u64>,
        total: u64,
        mut body: impl Stream<Item = Result<Bytes, E>> + Unpin,
    ) -> Result<ImportTicket, RegistryError> {
        // Dropped after the stage and the file, so an abort waiting on it finds them unlocked.
        let stop = Arc::new(watch::Sender::new(false));
        let mut stopped = stop.subscribe();
        let stage = Stage::open(&self.staging()?, id)?;
        if stage.journal.phase != Phase::Receiving {
            return Err(invalid(MISSING));
        }
        let part = stage.manifest()?.part(name)?;
        if range.is_empty() || range.end > total || total != part.size {
            return Err(invalid(OFFSET));
        }
        let file = File::options()
            .append(true)
            .create(true)
            .mode(PRIVATE_FILE)
            .custom_flags(libc::O_NOFOLLOW)
            .open(stage.path.join(&part.name))
            .map_err(storage)?;
        file.try_lock().map_err(|_| invalid(BUSY))?;
        if file.metadata().map_err(storage)?.len() != range.start {
            return Err(invalid(OFFSET));
        }
        let _upload = self.underway.list(id, stop);
        let mut file = AsyncFile::from_std(file);
        let mut remaining = range.end - range.start;
        loop {
            let chunk = tokio::select! {
                chunk = body.next() => chunk,
                _ = stopped.changed() => return Err(invalid(ABORTED)),
            };
            let Some(chunk) = chunk else {
                break;
            };
            let chunk = chunk.map_err(storage)?;
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or_else(|| invalid(OFFSET))?;
            file.write_all(&chunk).await.map_err(storage)?;
        }
        file.flush().await.map_err(storage)?;
        file.sync_data().await.map_err(storage)?;
        if remaining != 0 {
            return Err(invalid(OFFSET));
        }
        stage.ticket()
    }

    pub async fn finish_import(&self, id: ComputerId) -> Result<Imported, RegistryError> {
        let mut stage = Stage::open(&self.staging()?, id)?;
        if stage.is_export() {
            return Err(invalid(MISSING));
        }
        let imported = stage.imported()?;
        if matches!(stage.journal.phase, Phase::Verified | Phase::Mirroring) {
            return Ok(imported);
        }
        if !matches!(stage.journal.phase, Phase::Receiving | Phase::Installing) {
            return Err(invalid(BUSY));
        }
        if stage.journal.phase == Phase::Installing {
            self.rollback(&stage).await?;
        }
        for part in &stage.manifest()?.parts {
            let actual = inspect(stage.path.join(&part.name), part.name.clone()).await?;
            if actual.size != part.size || actual.sha256 != part.sha256 {
                return Err(invalid(MISMATCH));
            }
        }
        stage.journal.phase = Phase::Installing;
        stage.save()?;
        let result = async {
            if let Some(capture) = &imported.capture {
                self.backend
                    .load_capture(
                        capture,
                        &stage.path.join(ROOT),
                        u64::from(self.config.max_disk_gib) * GIB,
                    )
                    .await?;
            }
            if let Some(id) = imported.home {
                self.backend
                    .load_home(
                        &id.to_string(),
                        &stage.path.join(HOME),
                        u64::from(self.config.max_disk_gib) * GIB,
                    )
                    .await?;
            }
            stage.journal.phase = Phase::Verified;
            stage.save()
        }
        .await;
        if let Err(error) = result {
            self.rollback(&stage).await?;
            stage.journal.phase = Phase::Receiving;
            stage.save()?;
            return Err(error);
        }
        Ok(imported)
    }

    async fn rollback(&self, stage: &Stage) -> Result<(), RegistryError> {
        if stage.is_export() || stage.manifest()?.snapshot.is_some() {
            self.backend.discard_staged_capture(&stage.group()).await?;
        }
        if !stage.is_export() && stage.manifest()?.part(HOME).is_ok() {
            self.backend.remove_home(&stage.id.to_string()).await?;
        }
        Ok(())
    }

    async fn cleanup(&self, stage: &Stage) -> Result<(), RegistryError> {
        if matches!(stage.journal.phase, Phase::Adopting | Phase::Adopted) {
            self.undo_adoption(stage.id).await?;
        }
        if stage.journal.phase == Phase::Mirroring {
            if !self.mirror_owns_capture(stage).await? {
                self.rollback(stage).await?;
            }
        } else if stage.journal.phase == Phase::Committed {
            let id = stage.id;
            if self
                .with_store(move |store| store.lifecycle(id))
                .await?
                .as_ref()
                .is_some_and(independent::adopting)
            {
                return Err(invalid(BUSY));
            }
            self.backend.discard_staged_capture(&stage.group()).await?;
        } else if !matches!(stage.journal.phase, Phase::Exported | Phase::Receiving) {
            self.rollback(stage).await?;
        }
        remove_dir_all(&stage.path).await.map_err(storage)
    }

    pub async fn abort_import(&self, id: ComputerId) -> Result<(), RegistryError> {
        let root = self.staging()?;
        self.underway.stop(id).await;
        if !root.join(id.to_string()).try_exists().map_err(storage)? {
            return Ok(());
        }
        let stage = Stage::open(&root, id)?;
        if stage.is_export() {
            return Err(invalid(MISSING));
        }
        if stage.journal.phase == Phase::Committed {
            return Err(RegistryError::TransferCommitted);
        }
        self.cleanup(&stage).await
    }

    /// Stops a capture still under way first, so a cancelled transfer frees its source at once.
    pub async fn delete_export(&self, id: ComputerId) -> Result<(), RegistryError> {
        let root = self.staging()?;
        self.underway.stop(id).await;
        if !root.join(id.to_string()).try_exists().map_err(storage)? {
            return Ok(());
        }
        let stage = Stage::open(&root, id)?;
        if !stage.is_export() {
            return Err(invalid(MISSING));
        }
        self.cleanup(&stage).await
    }

    pub async fn expire_transfers(&self) -> Result<(), RegistryError> {
        let root = self.staging()?;
        let now = SystemTime::now();
        for entry in fs::read_dir(&root).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if file_name.starts_with(independent::RECEIPT_PREFIX) {
                let age = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .map_err(storage)?;
                if now.duration_since(age).unwrap_or_default() >= EXPIRY
                    && let Err(error) = fs::remove_file(entry.path())
                {
                    tracing::warn!(%error, file = %file_name, "could not delete an expired transfer receipt");
                }
                continue;
            }
            let Ok(id) = file_name.parse::<ComputerId>() else {
                continue;
            };
            let Ok(stage) = Stage::open(&root, id) else {
                continue;
            };
            // Only the hub's durable decision can resolve a provisional registration.
            if matches!(stage.journal.phase, Phase::Adopting | Phase::Adopted) {
                continue;
            }
            let latest = fs::read_dir(&stage.path)
                .map_err(storage)?
                .map(|file| file?.metadata()?.modified())
                .collect::<io::Result<Vec<_>>>()
                .map_err(storage)?
                .into_iter()
                .max();
            if latest.is_some_and(|time| now.duration_since(time).unwrap_or_default() >= EXPIRY)
                && let Err(error) = self.cleanup(&stage).await
            {
                tracing::warn!(%error, %id, "could not delete an expired transfer");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ExportManifest, GIB, HOME, INVALID, Kind, PROTOCOL, Part, SHA256_LEN, TRANSFER_PROTOCOL,
        oci_arch,
    };
    use serde_json::Value;
    use std::env::consts::ARCH;
    use test_case::test_case;

    const WRONG_ARCH: &str = "foreign";
    const SPACE: &str = "needs 18 GiB, this machine has 9 GiB free";
    const DISK_GIB: u32 = 9;
    const DISK: u64 = DISK_GIB as u64 * GIB;

    #[test_case(HOME, TRANSFER_PROTOCOL, DISK, SPACE; "counts_staging_and_installed_home")]
    #[test_case("../home.sparse", TRANSFER_PROTOCOL, u64::MAX, INVALID; "no_path_traversal")]
    #[test_case(HOME, TRANSFER_PROTOCOL + 1, u64::MAX, PROTOCOL; "future_protocol")]
    fn refuses_unsafe_imports(name: &str, protocol: u32, available: u64, message: &str) {
        let mut manifest = ExportManifest {
            protocol,
            arch: oci_arch(ARCH).into(),
            kind: Kind::Linked,
            record: Value::Null,
            parts: vec![Part {
                name: name.into(),
                size: DISK,
                sha256: "0".repeat(SHA256_LEN),
            }],
            snapshot: None,
            root_gib: 0,
            root_bytes: 0,
            job: None,
        };
        assert_eq!(
            manifest.check(available, DISK_GIB).unwrap_err().to_string(),
            message
        );
        manifest.protocol = TRANSFER_PROTOCOL;
        manifest.arch = WRONG_ARCH.into();
        let expected = format!(
            "this machine runs {}; this computer is {WRONG_ARCH}",
            oci_arch(ARCH)
        );
        assert_eq!(
            manifest.check(available, DISK_GIB).unwrap_err().to_string(),
            expected
        );
    }
}
