//! An in-memory backend for tests: computers change state as real ones do, commands replay the
//! output a test gave them, terminals echo their input until an `exit` line or a stop ends them,
//! and files live in a map.

mod templates;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::future::pending;
use std::io::{BufReader, Read, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{fmt, fs, iter};

use async_trait::async_trait;
use bytes::Bytes;
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use tempfile::{TempDir, tempfile};
use tokio::sync::Notify;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::time::sleep;

use self::templates::FakeCapture;
pub use self::templates::{
    NO_NETWORK_DEVICE, POLICY_REFUSED, POLICY_UNCONFIRMED, PolicyFailure, UNMANAGED_NETWORK,
};
use crate::archive;
use crate::backend::{
    BackendError, Cancel, Capture, Command, ComputerBackend, ComputerInfo, ComputerState,
    CreateSpec, Digests, ExecEvent, ExecRun, ExecSpec, FileRead, FileSlice, FreshSpec, ImageInfo,
    JobSummary, LogTail, PtyAttachment, PtyEvent, PtyJob, PtySize, PtySpec, PublishedPort, Resize,
    ResizeEffect, ResizePlan, Size, SizeField, Usage,
};
use crate::catalog::TITLE_LABEL;
use crate::firewall::Policy;
use crate::machine::Machine;
use crate::progress::{Layers, Meter, Moved, Phase, Progress, Report};
use crate::registry::{UPDATE_CHECK, UPDATE_DIRECT, restricts_admin, update_command};
use crate::sparse;

pub const BACKEND_KIND: &str = "fake";
const PREPARE_HOME: &str = include_str!("../../computer-images/prepare-home.sh");
pub const UNKNOWN_COMMAND_EXIT: i32 = 127;
pub const UNKNOWN_COMMAND_STDERR: &str = "fake backend: no output was set for this command\n";
/// What an update's system check reads from a fake computer's `/etc/os-release`.
const FAKE_OS_ID: &[u8] = b"ubuntu\n";
pub const FAILED_CREATE: &str = "fake backend: create failed as the test asked";
pub const FAILED_MOVE: &str = "fake backend: the port move failed as the test asked";
const NO_SUCH_FILE: &str = "fake backend: no such file";
const HUGE_FILE_READ: &str = "fake backend: a huge file was read past its size check";
/// The exit code a killed command reports, as a shell reports SIGKILL.
pub const KILLED_EXIT: i32 = 137;
const JOB_ENDED: &str = "fake backend: the terminal job ended";
/// The output a terminal job keeps for viewers that attach later.
const MAX_JOB_OUTPUT: usize = 64 * 1024;
/// The events a viewer that falls behind holds before the job waits for it.
const QUEUED_EVENTS: usize = 64;
const EXIT_LINE: &[u8] = b"exit";
/// Ctrl-U.
const CLEAR_LINE: u8 = 0x15;
/// A paced download moves in this many steps, then unpacks this many layers, a step each.
const PACED_STEPS: u64 = 40;
const PACED_LAYERS: usize = 4;
/// As large as `desktop-ubuntu`'s download.
const PACED_BYTES: u64 = 1_071_830_139;
/// Images under the reserved `.invalid` top-level domain, whose registry refuses every pull.
const REFUSING_REGISTRY: &str = ".invalid/";
/// What [`REFUSING_REGISTRY`] says, worded as a registry does.
const REFUSAL: &str = "DENIED: requested access to the resource is denied";
/// The machine fake computers run on. A running computer grows to its CPUs and memory without
/// a restart, and a boot asking for more memory fails.
pub const FAKE_MACHINE_CPUS: u32 = 8;
pub const FAKE_MACHINE_MEMORY_MIB: u32 = 64 * 1024;
pub const OUT_OF_MEMORY: &str = "fake backend: the machine has too little memory for this computer";
pub const FAILED_START: &str = "fake backend: the start failed as the test asked";
const NEEDS_RESTART: &str = "fake backend: this change needs a restart";
const DISK_ONLY_GROWS: &str = "fake backend: a disk only grows";
const UNTAGGED: &str = "fake backend: an archive image has no tags";

/// The output a command replays.
#[derive(Debug, Clone, Default)]
pub struct CannedExec {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
    /// After its output, the command runs until it is killed.
    pub hangs: bool,
    /// Replays each stream in chunks of at most this many bytes, stdout and stderr taking turns,
    /// as a pipe hands them over; each stream whole when unset.
    pub chunk: Option<usize>,
}

/// A file in a fake computer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FakeFile {
    Regular(
        #[serde(
            serialize_with = "serialize_bytes",
            deserialize_with = "deserialize_bytes"
        )]
        Bytes,
    ),
    /// A device, socket or directory.
    Special,
    /// A file of this many bytes, which a read past the size check fails on.
    Huge(u64),
}

fn serialize_bytes<S: Serializer>(bytes: &Bytes, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(bytes)
}

fn deserialize_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Bytes, D::Error> {
    Vec::<u8>::deserialize(deserializer).map(Bytes::from)
}

#[derive(Default)]
pub struct FakeBackend {
    inner: Mutex<FakeState>,
    execs: AtomicUsize,
    kills: Arc<AtomicUsize>,
    capacity_lock: Option<PathBuf>,
}

#[derive(Default)]
struct FakeState {
    transfers: Option<TempDir>,
    computers: BTreeMap<String, FakeComputer>,
    captures: HashMap<String, FakeCapture>,
    homes: HashMap<String, BTreeMap<String, FakeFile>>,
    launches: Vec<FreshSpec>,
    node_installs: Vec<(ComputerId, String, [u8; 32])>,
    node_builds: Vec<[u8; 32]>,
    next_capture: u64,
    commands: HashMap<Command, CannedExec>,
    images: HashMap<String, ImageInfo>,
    /// Images a create pulls, which no inspect finds before that.
    remote_images: HashMap<String, ImageInfo>,
    /// Every create asked for, in order, the failed ones too.
    creates: Vec<CreateSpec>,
    fail_next_create: bool,
    full_on_copy: bool,
    held_create: Option<(Progress, Arc<Notify>)>,
    /// What the next save of a size tells once it waits, and what lets it go on.
    held_save: Option<(Arc<Notify>, Arc<Notify>)>,
    /// What the next capture tells once it holds its disk and waits, as a long capture does.
    held_capture: Option<Arc<Notify>>,
    /// How long each step of a create's download takes, for an image not on this machine.
    download_pace: Option<Duration>,
    /// How many starts to come find a published port taken, as if another process held it.
    taken_starts: usize,
    fail_next_move: bool,
    failing_starts: usize,
    /// A change of size the next failed start saves, as another process would meanwhile.
    resize_on_failed_start: Option<Resize>,
    policy_failure: Option<PolicyFailure>,
    next_job: u64,
}

struct FakeComputer {
    state: ComputerState,
    /// What it was created with, its size the one its next start takes.
    spec: CreateSpec,
    /// The size it booted with while it runs.
    booted: Option<Size>,
    home: Option<String>,
    node: Option<ComputerId>,
    expires: Option<Instant>,
    policy: Option<Policy>,
    enforced: Option<Policy>,
    files: BTreeMap<String, FakeFile>,
    jobs: BTreeMap<String, Arc<FakeJob>>,
    /// Whether its boot turned off set-user-ID programs.
    restricted: bool,
    /// The paths read or written, each with the guest user it ran as, in order.
    file_users: Vec<(String, Option<String>)>,
}

impl FakeComputer {
    fn end_jobs(&mut self) {
        for job in mem::take(&mut self.jobs).into_values() {
            job.end(None);
        }
    }

    fn size(&self) -> Size {
        Size {
            cpus: u32::from(self.spec.cpus),
            memory_mib: self.spec.memory_mib,
            disk_gib: self.spec.disk_gib,
        }
    }

    fn save(&mut self, size: &Size) -> Result<(), BackendError> {
        self.spec.cpus = u8::try_from(size.cpus)
            .map_err(|_| BackendError::Invalid(format!("{} CPUs is too many", size.cpus)))?;
        self.spec.memory_mib = size.memory_mib;
        self.spec.disk_gib = size.disk_gib;
        Ok(())
    }

    /// Boots it with the size it saved, refused when the machine has too little memory.
    fn boot(&mut self) -> Result<(), BackendError> {
        if self.spec.memory_mib > FAKE_MACHINE_MEMORY_MIB {
            return Err(BackendError::Runtime(OUT_OF_MEMORY.to_owned()));
        }
        self.state = ComputerState::Running;
        self.booted = Some(self.size());
        self.enforced = self.policy.clone();
        Ok(())
    }

    fn halt(&mut self) {
        self.state = ComputerState::Stopped;
        self.booted = None;
        self.enforced = None;
        self.restricted = false;
        self.end_jobs();
    }

    fn info(&self, name: &str) -> ComputerInfo {
        ComputerInfo {
            name: name.to_owned(),
            state: self.state,
            running: self.booted.clone(),
        }
    }

    /// When each field `resize` changes takes effect, and the fields that cannot change.
    fn plan(&self, resize: &Resize) -> ResizePlan {
        let saved = self.size();
        let wanted = resize.applied_to(&saved);
        let mut plan = ResizePlan::default();
        let live = |to: u32, most: u32| match &self.booted {
            None => ResizeEffect::NextStart,
            Some(_) if to <= most => ResizeEffect::Now,
            Some(_) => ResizeEffect::AfterRestart,
        };
        if wanted.cpus != saved.cpus {
            plan.effects
                .push((SizeField::Cpus, live(wanted.cpus, FAKE_MACHINE_CPUS)));
        }
        if wanted.memory_mib != saved.memory_mib {
            plan.effects.push((
                SizeField::MemoryMib,
                live(wanted.memory_mib, FAKE_MACHINE_MEMORY_MIB),
            ));
        }
        if resize.disk_gib.is_some() {
            match wanted.disk_gib > saved.disk_gib {
                true => plan.effects.push((
                    SizeField::DiskGib,
                    match self.booted {
                        Some(_) => ResizeEffect::Now,
                        None => ResizeEffect::NextStart,
                    },
                )),
                false => plan.conflicts.push(DISK_ONLY_GROWS.to_owned()),
            }
        }
        plan
    }
}

fn transfer_error(error: impl fmt::Display) -> BackendError {
    BackendError::Runtime(error.to_string())
}

impl FakeBackend {
    pub fn node_disks(&self, name: &str) -> Option<ComputerId> {
        self.state().computers.get(name)?.node
    }

    pub fn node_installs(&self) -> Vec<(ComputerId, String, [u8; 32])> {
        self.state().node_installs.clone()
    }

    /// Makes `builds` the verified archives that match this hub, newest first.
    pub fn set_node_builds(&self, builds: Vec<[u8; 32]>) {
        self.state().node_builds = builds;
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// A backend whose registries lock `path` around their capacity checks, as those of
    /// separate processes do.
    pub fn with_capacity_lock(path: PathBuf) -> Self {
        Self {
            capacity_lock: Some(path),
            ..Self::default()
        }
    }

    pub fn on_exec(&self, command: Command, output: CannedExec) {
        self.state().commands.insert(command, output);
    }

    pub fn add_image(&self, reference: &str, image: ImageInfo) {
        self.state().images.insert(reference.to_owned(), image);
    }

    /// An image that only a create pulls, as a registry's image is before its first use.
    pub fn add_remote_image(&self, reference: &str, image: ImageInfo) {
        self.state()
            .remote_images
            .insert(reference.to_owned(), image);
    }

    pub fn fail_next_create(&self) {
        self.state().fail_next_create = true;
    }

    pub fn fill_disk_on_copy(&self) {
        self.state().full_on_copy = true;
    }

    /// Makes the next create report `progress`, then wait until the answer is notified.
    pub fn hold_next_create(&self, progress: Progress) -> Arc<Notify> {
        let release = Arc::new(Notify::new());
        self.state().held_create = Some((progress, Arc::clone(&release)));
        release
    }

    /// Makes the next capture take its disk, notify the answer, and then wait for good.
    pub fn hold_next_capture(&self) -> Arc<Notify> {
        let waiting = Arc::new(Notify::new());
        self.state().held_capture = Some(Arc::clone(&waiting));
        waiting
    }

    /// Makes the next save of a size notify the first [`Notify`] and wait for the second.
    pub fn hold_next_save(&self) -> (Arc<Notify>, Arc<Notify>) {
        let (waiting, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        self.state().held_save = Some((Arc::clone(&waiting), Arc::clone(&release)));
        (waiting, release)
    }

    /// Makes each create download an image not on this machine in steps of `step`, and refuse
    /// an image whose registry is under `.invalid`.
    pub fn pace_downloads(&self, step: Duration) {
        self.state().download_pace = Some(step);
    }

    /// Makes the next `starts` starts find a published port taken.
    pub fn take_ports_at_start(&self, starts: usize) {
        self.state().taken_starts = starts;
    }

    pub fn fail_next_move(&self) {
        self.state().fail_next_move = true;
    }

    /// Makes the next `starts` starts fail.
    pub fn fail_starts(&self, starts: usize) {
        self.state().failing_starts = starts;
    }

    /// Makes the next failed start also save `resize`, as another process would meanwhile.
    pub fn resize_on_failed_start(&self, resize: Resize) {
        self.state().resize_on_failed_start = Some(resize);
    }

    /// Drops a computer as if the backend lost it.
    pub fn forget(&self, name: &str) {
        self.state().forget(name);
    }

    /// The digests of the system captures it holds.
    pub fn captures(&self) -> Vec<String> {
        let state = self.state();
        state.captures.values().map(|c| c.digest.clone()).collect()
    }

    /// Puts `file` at `path` in a running computer.
    pub fn put_file(&self, name: &str, path: &str, file: FakeFile) -> Result<(), BackendError> {
        self.with_running(name, |computer| {
            computer.files.insert(path.to_owned(), file);
            Ok(())
        })
    }

    /// Whether running computer `name`'s boot turned off set-user-ID programs.
    pub fn restricted(&self, name: &str) -> bool {
        self.state()
            .computers
            .get(name)
            .is_some_and(|computer| computer.restricted)
    }

    /// The paths read or written in computer `name`, each with the guest user it ran as.
    pub fn file_users(&self, name: &str) -> Vec<(String, Option<String>)> {
        self.state()
            .computers
            .get(name)
            .map(|computer| computer.file_users.clone())
            .unwrap_or_default()
    }

    /// How many commands started.
    pub fn execs(&self) -> usize {
        self.execs.load(Ordering::SeqCst)
    }

    /// How many commands were killed.
    pub fn kills(&self) -> usize {
        self.kills.load(Ordering::SeqCst)
    }

    /// The host ports `name` publishes.
    pub fn ports_of(&self, name: &str) -> Vec<PublishedPort> {
        self.state()
            .computers
            .get(name)
            .map(|computer| computer.spec.ports.clone())
            .unwrap_or_default()
    }

    pub fn image_of(&self, name: &str) -> Option<String> {
        self.state()
            .computers
            .get(name)
            .map(|computer| computer.spec.image.clone())
    }

    /// Every create asked for, in order, the failed ones too.
    pub fn creates(&self) -> Vec<CreateSpec> {
        self.state().creates.clone()
    }

    fn state(&self) -> MutexGuard<'_, FakeState> {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        for computer in state.computers.values_mut() {
            if computer
                .expires
                .is_some_and(|deadline| deadline <= Instant::now())
            {
                computer.halt();
                computer.expires = None;
            }
        }
        state
    }

    fn with_running<T>(
        &self,
        name: &str,
        work: impl FnOnce(&mut FakeComputer) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let mut state = self.state();
        let computer = state
            .computers
            .get_mut(name)
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))?;
        if !computer.state.is_up() {
            return Err(BackendError::NotRunning(name.to_owned()));
        }
        work(computer)
    }

    fn with_computer<T>(
        &self,
        name: &str,
        work: impl FnOnce(&mut FakeComputer) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let mut state = self.state();
        let computer = state
            .computers
            .get_mut(name)
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))?;
        work(computer)
    }
}

#[async_trait]
impl ComputerBackend for FakeBackend {
    fn kind(&self) -> &'static str {
        BACKEND_KIND
    }

    fn supports_templates(&self) -> bool {
        true
    }

    async fn capture(&self, name: &str, group: &str) -> Result<Capture, BackendError> {
        let (capture, held) = {
            let mut state = self.state();
            (state.capture(name, group)?, state.held_capture.take())
        };
        if let Some(waiting) = held {
            waiting.notify_one();
            pending::<()>().await;
        }
        Ok(capture)
    }

    async fn recover_capture(
        &self,
        name: &str,
        group: &str,
    ) -> Result<Option<Capture>, BackendError> {
        self.state().recover_capture(name, group)
    }

    async fn validate_capture(&self, capture: &Capture) -> Result<(), BackendError> {
        self.state().checked_capture(capture).map(drop)
    }

    async fn remove_capture(&self, capture: &Capture) -> Result<(), BackendError> {
        self.state().remove_capture(capture)
    }

    fn transfer_root(&self) -> Result<PathBuf, BackendError> {
        let mut state = self.state();
        if let Some(dir) = &state.transfers {
            return Ok(dir.path().join("transfers"));
        }
        let dir = TempDir::new().map_err(transfer_error)?;
        Ok(state.transfers.insert(dir).path().join("transfers"))
    }

    fn free_bytes(&self) -> Result<u64, BackendError> {
        Ok(u64::MAX)
    }

    async fn digests(&self) -> Result<Digests, BackendError> {
        let state = self.state();
        Ok(Digests {
            images: state
                .images
                .values()
                .filter_map(|image| image.digest.clone())
                .collect(),
        })
    }

    async fn save_capture(
        &self,
        capture: &Capture,
        path: &Path,
        _: &[String],
    ) -> Result<(), BackendError> {
        let state = self.state();
        let saved = state.checked_capture(capture)?;
        let archive = serde_json::to_vec(saved).map_err(transfer_error)?;
        fs::write(path, archive).map_err(transfer_error)
    }

    async fn load_capture(
        &self,
        capture: &Capture,
        path: &Path,
        _: u64,
    ) -> Result<(), BackendError> {
        let saved: FakeCapture = serde_json::from_slice(&fs::read(path).map_err(transfer_error)?)
            .map_err(transfer_error)?;
        let mut state = self.state();
        if saved.digest != capture.digest || state.captures.contains_key(&capture.group) {
            return Err(BackendError::Invalid(
                "the imported snapshot does not match".into(),
            ));
        }
        state.captures.insert(capture.group.clone(), saved);
        Ok(())
    }

    async fn discard_staged_capture(&self, group: &str) -> Result<(), BackendError> {
        self.state().captures.remove(group);
        Ok(())
    }

    /// The size of what the disk holds, written out.
    async fn usage(&self, disk: Usage<'_>) -> Result<u64, BackendError> {
        let state = self.state();
        let written = match disk {
            Usage::Computer(name) => state
                .computers
                .get(name)
                .map(|computer| serde_json::to_vec(&computer.files)),
            Usage::Home(id) => state.homes.get(id).map(serde_json::to_vec),
            Usage::Capture(capture) => Some(serde_json::to_vec(state.checked_capture(capture)?)),
        };
        Ok(written
            .transpose()
            .map_err(transfer_error)?
            .map_or(0, |bytes| bytes.len() as u64))
    }

    /// Writes the home's files as a disk the way the runtime writes a home disk.
    async fn save_home(&self, id: &str, path: &Path) -> Result<(), BackendError> {
        let files = serde_json::to_vec(
            self.state()
                .homes
                .get(id)
                .ok_or_else(|| BackendError::NotFound(id.into()))?,
        )
        .map_err(transfer_error)?;
        let mut disk = tempfile().map_err(transfer_error)?;
        disk.write_all(&files).map_err(transfer_error)?;
        let output = File::create_new(path).map_err(transfer_error)?;
        sparse::encode(&disk, &output).map_err(transfer_error)
    }

    async fn load_home(&self, id: &str, path: &Path, limit: u64) -> Result<(), BackendError> {
        let mut disk = tempfile().map_err(transfer_error)?;
        let input = BufReader::new(File::open(path).map_err(transfer_error)?);
        sparse::decode(input, &disk, limit).map_err(transfer_error)?;
        let mut files = Vec::new();
        disk.read_to_end(&mut files).map_err(transfer_error)?;
        let files = serde_json::from_slice(&files).map_err(transfer_error)?;
        self.state().install_home(id, files)
    }

    async fn create_home(&self, id: &str, disk_gib: u32) -> Result<(), BackendError> {
        if disk_gib == 0 {
            return Err(BackendError::Invalid(
                "a home disk needs at least 1 GiB".into(),
            ));
        }
        self.state().install_home(id, BTreeMap::new())
    }

    async fn copy_home(&self, source: &str, target: &str) -> Result<(), BackendError> {
        self.state().copy_home(source, target)
    }

    async fn verify_home(&self, name: &str, home: &str) -> Result<(), BackendError> {
        self.with_computer(name, |computer| {
            if computer.home.as_deref() != Some(home) || computer.node.is_some() {
                return Err(BackendError::Invalid(
                    "the private home disk does not match the computer".into(),
                ));
            }
            Ok(())
        })
    }

    async fn verify_boot_home(&self, name: &str, id: ComputerId) -> Result<(), BackendError> {
        self.with_computer(name, |computer| {
            if computer.home.as_ref() != Some(&id.to_string())
                || computer.node.is_some_and(|node| node != id)
            {
                return Err(BackendError::Invalid(
                    "the private home disk does not match the computer".into(),
                ));
            }
            Ok(())
        })
    }

    async fn prepare_node_disks(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        enabled: bool,
    ) -> Result<(), BackendError> {
        if private_home {
            self.verify_boot_home(name, id).await?;
        }
        self.with_computer(name, |computer| {
            if computer.state.is_up() {
                return Err(BackendError::StillRunning(name.into()));
            }
            computer.node = enabled.then_some(id);
            Ok(())
        })
    }

    async fn remove_node_disks(&self, _id: ComputerId) -> Result<(), BackendError> {
        Ok(())
    }

    async fn verify_node_disks(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
    ) -> Result<(), BackendError> {
        if private_home {
            self.verify_boot_home(name, id).await?;
        }
        if self.node_disks(name) != Some(id) {
            return Err(BackendError::NotFound(name.into()));
        }
        Ok(())
    }

    async fn node_builds(&self) -> Result<Vec<[u8; 32]>, BackendError> {
        Ok(self.state().node_builds.clone())
    }

    async fn reconcile_local_node(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        user: &str,
        digest: [u8; 32],
    ) -> Result<(), BackendError> {
        self.verify_node_disks(name, id, private_home).await?;
        self.state()
            .node_installs
            .push((id, user.to_owned(), digest));
        Ok(())
    }

    async fn remove_home(&self, id: &str) -> Result<(), BackendError> {
        self.state().remove_home(id)
    }

    async fn launch(&self, spec: &FreshSpec) -> Result<ComputerInfo, BackendError> {
        self.state().launch(spec)
    }

    async fn initial_home(
        &self,
        name: &str,
        _user: &str,
        request: Vec<u8>,
    ) -> Result<Bytes, BackendError> {
        self.with_running(name, |_| Ok(()))?;
        let body: Value = serde_json::from_slice(&request)
            .map_err(|error| BackendError::Invalid(error.to_string()))?;
        let files = if body["area"] == "draft" {
            [("notes.txt", "Tm90ZXMK", 6), (".ssh", "", 0)]
        } else {
            [
                ("README.txt", "V2VsY29tZQo=", 8),
                (".bashrc", "IyBTaGVsbAo=", 8),
            ]
        };
        let mut entries = Vec::new();
        for (path, content, size) in files {
            if content.is_empty() {
                entries.push(json!({"path":path,"kind":"excluded","size":0,"token":"","executable":false,"warning":"Private keys"}));
            } else {
                if body["action"] == "read" && body["path"] == path && body["token"] == path {
                    return Ok(Bytes::from(json!({"content":content}).to_string()));
                }
                entries.push(
                    json!({"path":path,"kind":"file","size":size,"token":path,"executable":false}),
                );
            }
        }
        if body["action"] != "list" {
            return Err(BackendError::Invalid(
                "This test computer only lists and reads example files.".into(),
            ));
        }
        Ok(Bytes::from(json!({"entries":entries}).to_string()))
    }

    fn supports_firewall(&self) -> bool {
        true
    }

    async fn replace_policy(
        &self,
        name: &str,
        policy: &Policy,
        desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        self.state().replace_policy(name, policy, desktop)
    }

    async fn verify_policy(
        &self,
        name: &str,
        policy: &Policy,
        desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        self.state().verify_policy(name, policy, desktop)
    }

    fn machine(&self) -> Option<Machine> {
        Some(Machine {
            cpus: FAKE_MACHINE_CPUS,
            memory_mib: FAKE_MACHINE_MEMORY_MIB,
        })
    }

    fn capacity_lock(&self) -> Option<&Path> {
        self.capacity_lock.as_deref()
    }

    async fn create(
        &self,
        spec: &CreateSpec,
        report: Report<'_>,
        cancel: &Cancel,
    ) -> Result<ComputerInfo, BackendError> {
        let paced = {
            let state = self.state();
            state
                .download_pace
                .filter(|_| !state.images.contains_key(&spec.image))
        };
        if let Some(step) = paced {
            tokio::select! {
                paced = paced_download(step, &spec.image, report) => paced?,
                () = cancel.cancelled() => return Err(BackendError::Cancelled(spec.name.clone())),
            }
        }
        let held = self.state().held_create.take();
        if let Some((progress, release)) = held {
            report(progress);
            tokio::select! {
                () = release.notified() => {}
                () = cancel.cancelled() => return Err(BackendError::Cancelled(spec.name.clone())),
            }
        }
        let mut state = self.state();
        state.creates.push(spec.clone());
        if std::mem::take(&mut state.fail_next_create) {
            return Err(BackendError::Runtime(FAILED_CREATE.to_owned()));
        }
        if state.computers.contains_key(&spec.name) {
            return Err(BackendError::AlreadyExists(spec.name.clone()));
        }
        let mut files = BTreeMap::new();
        for file in &spec.files {
            let contents = std::fs::read(&file.host)
                .map_err(|error| BackendError::Runtime(error.to_string()))?;
            files.insert(file.guest.clone(), FakeFile::Regular(contents.into()));
        }
        if let Some(image) = state.remote_images.remove(&spec.image) {
            state.images.insert(spec.image.clone(), image);
        }
        let policy = spec.firewall.clone();
        let mut computer = FakeComputer {
            state: ComputerState::Running,
            booted: None,
            home: None,
            node: None,
            expires: None,
            policy: policy.clone(),
            enforced: policy,
            spec: spec.clone(),
            files,
            jobs: BTreeMap::new(),
            restricted: false,
            file_users: Vec::new(),
        };
        computer.booted = Some(computer.size());
        let info = computer.info(&spec.name);
        state.computers.insert(spec.name.clone(), computer);
        Ok(info)
    }

    async fn start(&self, name: &str) -> Result<(), BackendError> {
        {
            let mut state = self.state();
            if state.taken_starts > 0 {
                state.taken_starts -= 1;
                return Err(BackendError::AddressInUse);
            }
        }
        let mut state = self.state();
        let failing = state.failing_starts > 0;
        state.failing_starts = state.failing_starts.saturating_sub(1);
        let meanwhile = failing
            .then(|| state.resize_on_failed_start.take())
            .flatten();
        let computer = state
            .computers
            .get_mut(name)
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))?;
        if let Some(resize) = meanwhile {
            computer.save(&resize.applied_to(&computer.size()))?;
        }
        match failing {
            true => Err(BackendError::Runtime(FAILED_START.to_owned())),
            false => computer.boot(),
        }
    }

    async fn stop(&self, name: &str) -> Result<(), BackendError> {
        self.with_computer(name, |computer| {
            computer.halt();
            Ok(())
        })
    }

    async fn size(&self, name: &str) -> Result<Size, BackendError> {
        self.with_computer(name, |computer| Ok(computer.size()))
    }

    async fn plan_resize(&self, name: &str, resize: &Resize) -> Result<ResizePlan, BackendError> {
        self.with_computer(name, |computer| Ok(computer.plan(resize)))
    }

    async fn resize_live(&self, name: &str, resize: &Resize) -> Result<(), BackendError> {
        self.with_computer(name, |computer| {
            let plan = computer.plan(resize);
            if let Some(conflict) = plan.conflicts.into_iter().next() {
                return Err(BackendError::Invalid(conflict));
            }
            if computer.booted.is_none() {
                return Err(BackendError::NotRunning(name.to_owned()));
            }
            if plan
                .effects
                .iter()
                .any(|(_, effect)| *effect != ResizeEffect::Now)
            {
                return Err(BackendError::Invalid(NEEDS_RESTART.to_owned()));
            }
            let wanted = resize.applied_to(&computer.size());
            computer.save(&wanted)?;
            computer.booted = Some(wanted);
            Ok(())
        })
    }

    async fn save_size(&self, name: &str, resize: &Resize) -> Result<(), BackendError> {
        let held = self.state().held_save.take();
        if let Some((waiting, release)) = held {
            waiting.notify_one();
            release.notified().await;
        }
        self.with_computer(name, |computer| {
            if let Some(conflict) = computer.plan(resize).conflicts.into_iter().next() {
                return Err(BackendError::Invalid(conflict));
            }
            computer.save(&resize.applied_to(&computer.size()))
        })
    }

    async fn move_port(
        &self,
        name: &str,
        port: PublishedPort,
        to: u16,
    ) -> Result<(), BackendError> {
        let mut state = self.state();
        if mem::take(&mut state.fail_next_move) {
            return Err(BackendError::Runtime(FAILED_MOVE.to_owned()));
        }
        let computer = state
            .computers
            .get_mut(name)
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))?;
        let published = computer
            .spec
            .ports
            .iter_mut()
            .find(|published| **published == port)
            .ok_or_else(|| {
                BackendError::Invalid(format!("`{name}` publishes no port {}", port.host))
            })?;
        published.host = to;
        Ok(())
    }

    async fn remove(&self, name: &str) -> Result<(), BackendError> {
        let mut state = self.state();
        match state.computers.get(name) {
            None => Err(BackendError::NotFound(name.to_owned())),
            Some(computer) if computer.state.is_up() => {
                Err(BackendError::StillRunning(name.to_owned()))
            }
            Some(_) => {
                state.forget(name);
                Ok(())
            }
        }
    }

    async fn info(&self, name: &str) -> Result<ComputerInfo, BackendError> {
        self.with_computer(name, |computer| Ok(computer.info(name)))
    }

    async fn list(&self) -> Result<Vec<ComputerInfo>, BackendError> {
        Ok(self
            .state()
            .computers
            .iter()
            .map(|(name, computer)| computer.info(name))
            .collect())
    }

    async fn exec(&self, name: &str, spec: &ExecSpec) -> Result<Box<dyn ExecRun>, BackendError> {
        let private_home = self.with_running(name, |computer| Ok(computer.home.is_some()))?;
        let (program, args) = spec.command.program_and_args()?;
        let restricts = restricts_admin(&spec.command);
        let output = self
            .state()
            .commands
            .get(&spec.command)
            .cloned()
            .or_else(|| restricts.then(CannedExec::default))
            .or_else(|| {
                (spec.command == update_command(UPDATE_CHECK)).then(|| CannedExec {
                    stdout: FAKE_OS_ID.to_vec(),
                    ..CannedExec::default()
                })
            })
            .or_else(|| (spec.command == update_command(UPDATE_DIRECT)).then(CannedExec::default))
            .or_else(|| {
                (matches!(
                    (program, args.as_slice()),
                    (
                        "/bin/sh",
                        [
                            "-ec",
                            crate::registry::CONTROL_SCRIPT,
                            "caudra-control",
                            "first" | "later",
                            _
                        ]
                    )
                ) || private_home
                    && matches!(
                        (program, args.as_slice()),
                        (
                            "/bin/sh",
                            [
                                "-ec",
                                PREPARE_HOME,
                                "caudra-home",
                                "new" | "existing",
                                "draft" | "computer",
                                _
                            ]
                        )
                    ))
                .then(CannedExec::default)
            })
            .unwrap_or_else(|| CannedExec {
                stderr: UNKNOWN_COMMAND_STDERR.as_bytes().to_vec(),
                code: UNKNOWN_COMMAND_EXIT,
                ..CannedExec::default()
            });
        let chunk = output.chunk.unwrap_or(usize::MAX).max(1);
        let mut stdout = output.stdout.chunks(chunk);
        let mut stderr = output.stderr.chunks(chunk);
        let mut events = VecDeque::new();
        loop {
            let (out, err) = (stdout.next(), stderr.next());
            if out.is_none() && err.is_none() {
                break;
            }
            events.extend(out.map(|bytes| ExecEvent::Stdout(Bytes::copy_from_slice(bytes))));
            events.extend(err.map(|bytes| ExecEvent::Stderr(Bytes::copy_from_slice(bytes))));
        }
        if !output.hangs {
            events.push_back(ExecEvent::Exited(output.code));
        }
        if restricts && !output.hangs && output.code == 0 {
            self.with_running(name, |computer| {
                computer.restricted = true;
                Ok(())
            })?;
        }
        self.execs.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeRun {
            events,
            hangs: output.hangs,
            kills: Arc::clone(&self.kills),
        }))
    }

    async fn start_pty(&self, name: &str, spec: &PtySpec) -> Result<PtyJob, BackendError> {
        let (program, args) = spec.command.program_and_args()?;
        let command = iter::once(program).chain(args).map(str::to_owned).collect();
        let id = {
            let mut state = self.state();
            state.next_job += 1;
            state.next_job.to_string()
        };
        let job = Arc::new(FakeJob {
            command,
            ..FakeJob::default()
        });
        self.with_running(name, |computer| {
            computer.jobs.insert(id.clone(), Arc::clone(&job));
            Ok(())
        })?;
        Ok(PtyJob {
            id,
            attachment: Box::new(job.attach(0)),
        })
    }

    async fn attach_pty(
        &self,
        name: &str,
        job: &str,
        replay_bytes: usize,
    ) -> Result<Box<dyn PtyAttachment>, BackendError> {
        let job = self.with_running(name, |computer| {
            computer
                .jobs
                .get(job)
                .filter(|job| !job.ended())
                .cloned()
                .ok_or_else(|| BackendError::Invalid(format!("no job `{job}` runs in `{name}`")))
        })?;
        Ok(Box::new(job.attach(replay_bytes)))
    }

    async fn jobs(&self, name: &str) -> Result<Vec<JobSummary>, BackendError> {
        self.with_running(name, |computer| {
            Ok(computer
                .jobs
                .iter()
                .filter(|(_, job)| !job.ended())
                .map(|(id, job)| JobSummary {
                    id: id.clone(),
                    command: job.command.clone(),
                    tty: true,
                    running: true,
                })
                .collect())
        })
    }

    async fn read_file(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
        user: Option<&str>,
    ) -> Result<FileSlice, BackendError> {
        let file = self.with_running(name, |computer| {
            computer
                .file_users
                .push((path.to_owned(), user.map(str::to_owned)));
            computer
                .files
                .get(path)
                .cloned()
                .ok_or_else(|| BackendError::Runtime(format!("{NO_SUCH_FILE}: {path}")))
        })?;
        let bytes = match file {
            FakeFile::Special => return Err(BackendError::NotAFile(path.to_owned())),
            FakeFile::Huge(size) => {
                read.check(path, size)?;
                return Err(BackendError::Runtime(HUGE_FILE_READ.to_owned()));
            }
            FakeFile::Regular(bytes) => bytes,
        };
        let size = bytes.len() as u64;
        read.check(path, size)?;
        let start = usize::try_from(read.offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let end = start.saturating_add(read.length).min(bytes.len());
        Ok(FileSlice {
            bytes: bytes.slice(start..end),
            size,
        })
    }

    async fn write_file(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
        user: Option<&str>,
    ) -> Result<(), BackendError> {
        self.with_running(name, |computer| {
            computer
                .file_users
                .push((path.to_owned(), user.map(str::to_owned)));
            computer.files.insert(
                path.to_owned(),
                FakeFile::Regular(Bytes::copy_from_slice(contents)),
            );
            Ok(())
        })
    }

    async fn copy_from_host(
        &self,
        name: &str,
        host: &Path,
        guest: &str,
    ) -> Result<(), BackendError> {
        let contents =
            std::fs::read(host).map_err(|error| BackendError::Runtime(error.to_string()))?;
        self.write_file(name, guest, &contents, None).await
    }

    async fn copy_to_host(&self, name: &str, guest: &str, host: &Path) -> Result<(), BackendError> {
        let whole = FileRead {
            offset: 0,
            length: usize::MAX,
            max_size: None,
        };
        let contents = self.read_file(name, guest, whole, None).await?.bytes;
        std::fs::write(host, contents).map_err(|error| BackendError::Runtime(error.to_string()))
    }

    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo, BackendError> {
        self.state()
            .images
            .get(reference)
            .cloned()
            .ok_or_else(|| BackendError::ImageNotFound(reference.to_owned()))
    }

    async fn load_image(
        &self,
        archive: &Path,
        tags: &[String],
        report: Report<'_>,
    ) -> Result<Vec<String>, BackendError> {
        report(Progress::of(Phase::Reading));
        let summary =
            archive::inspect(archive).map_err(|error| BackendError::Invalid(error.to_string()))?;
        let mut references = Vec::new();
        for (index, image) in summary.images.iter().enumerate() {
            let tagged = match index {
                0 => tags,
                _ => &[],
            };
            let named: Vec<String> = image.references.iter().chain(tagged).cloned().collect();
            if named.is_empty() {
                return Err(BackendError::Invalid(UNTAGGED.to_owned()));
            }
            let labels: BTreeMap<String, String> = image
                .title
                .iter()
                .map(|title| (TITLE_LABEL.to_owned(), title.clone()))
                .collect();
            for reference in &named {
                self.add_image(
                    reference,
                    ImageInfo {
                        labels: labels.clone(),
                        ..ImageInfo::default()
                    },
                );
            }
            references.extend(named);
        }
        Ok(references)
    }

    async fn logs(&self, name: &str, _max_bytes: usize) -> Result<LogTail, BackendError> {
        self.info(name).await.map(|_| LogTail::default())
    }
}

/// A download of [`PACED_BYTES`] and an unpack of [`PACED_LAYERS`], a step of `step` each, which
/// a registry under [`REFUSING_REGISTRY`] refuses after its first step.
async fn paced_download(
    step: Duration,
    image: &str,
    report: Report<'_>,
) -> Result<(), BackendError> {
    let mut meter = Meter::default();
    for done_steps in 0..=PACED_STEPS {
        let done = PACED_BYTES * done_steps / PACED_STEPS;
        let moved = Moved {
            done,
            fresh: done,
            total: Some(PACED_BYTES),
            ..Moved::of(Phase::Downloading)
        };
        report(meter.measure(moved, Instant::now()));
        sleep(step).await;
        if image.contains(REFUSING_REGISTRY) {
            return Err(BackendError::ImageRefused {
                reference: image.to_owned(),
                detail: REFUSAL.to_owned(),
            });
        }
    }
    for done in 0..PACED_LAYERS {
        report(Progress {
            layers: Some(Layers {
                done,
                count: PACED_LAYERS,
            }),
            ..Progress::of(Phase::Unpacking)
        });
        sleep(step).await;
    }
    Ok(())
}

struct FakeRun {
    events: VecDeque<ExecEvent>,
    hangs: bool,
    kills: Arc<AtomicUsize>,
}

#[async_trait]
impl ExecRun for FakeRun {
    /// The canned events, then, for a command that hangs, nothing until it is killed.
    async fn next(&mut self) -> Result<Option<ExecEvent>, BackendError> {
        match self.events.pop_front() {
            None if self.hangs => pending().await,
            event => Ok(event),
        }
    }

    async fn kill(&mut self) -> Result<(), BackendError> {
        self.kills.fetch_add(1, Ordering::SeqCst);
        self.hangs = false;
        self.events = VecDeque::from([ExecEvent::Exited(KILLED_EXIT)]);
        Ok(())
    }
}

/// A shell that echoes what is typed into it and exits on an `exit` line.
#[derive(Default)]
struct FakeJob {
    command: Vec<String>,
    state: Mutex<JobState>,
}

#[derive(Default)]
struct JobState {
    /// The last [`MAX_JOB_OUTPUT`] bytes it wrote, which a new viewer replays.
    output: VecDeque<u8>,
    line: Vec<u8>,
    viewers: Vec<Sender<PtyEvent>>,
    ended: bool,
}

impl FakeJob {
    fn state(&self) -> MutexGuard<'_, JobState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ended(&self) -> bool {
        self.state().ended
    }

    fn attach(self: &Arc<Self>, replay_bytes: usize) -> FakeAttachment {
        let (sender, receiver) = channel(QUEUED_EVENTS);
        let mut state = self.state();
        let replay: Vec<u8> = state
            .output
            .iter()
            .skip(state.output.len().saturating_sub(replay_bytes))
            .copied()
            .collect();
        if !replay.is_empty() {
            let _ = sender.try_send(PtyEvent::Output(replay.into()));
        }
        if !state.ended {
            state.viewers.push(sender);
        }
        FakeAttachment {
            job: Arc::clone(self),
            receiver: tokio::sync::Mutex::new(receiver),
        }
    }

    /// Echoes `input` to every viewer, waiting for room in each, and ends the job on an `exit`
    /// line.
    async fn type_in(&self, input: &[u8]) -> Result<(), BackendError> {
        let (viewers, exits) = {
            let mut state = self.state();
            if state.ended {
                return Err(BackendError::Runtime(JOB_ENDED.to_owned()));
            }
            state.output.extend(input);
            let overflow = state.output.len().saturating_sub(MAX_JOB_OUTPUT);
            state.output.drain(..overflow);
            let mut exits = false;
            for byte in input {
                match byte {
                    b'\r' | b'\n' => {
                        exits |= state.line == EXIT_LINE;
                        state.line.clear();
                    }
                    &CLEAR_LINE => state.line.clear(),
                    byte => state.line.push(*byte),
                }
            }
            state.viewers.retain(|viewer| !viewer.is_closed());
            (state.viewers.clone(), exits)
        };
        let chunk = Bytes::copy_from_slice(input);
        for viewer in viewers {
            let _ = viewer.send(PtyEvent::Output(chunk.clone())).await;
        }
        if exits {
            self.end(Some(0));
        }
        Ok(())
    }

    /// Tells each viewer the job exited, then closes their streams.
    fn end(&self, code: Option<i32>) {
        let mut state = self.state();
        state.ended = true;
        for viewer in state.viewers.drain(..) {
            let _ = viewer.try_send(PtyEvent::Exited(code));
        }
    }
}

struct FakeAttachment {
    job: Arc<FakeJob>,
    receiver: tokio::sync::Mutex<Receiver<PtyEvent>>,
}

#[async_trait]
impl PtyAttachment for FakeAttachment {
    async fn write(&self, input: &[u8]) -> Result<(), BackendError> {
        self.job.type_in(input).await
    }

    async fn resize(&self, _size: &PtySize) -> Result<(), BackendError> {
        Ok(())
    }

    async fn recv(&self) -> Result<Option<PtyEvent>, BackendError> {
        Ok(self.receiver.lock().await.recv().await)
    }

    async fn detach(&self) -> Result<(), BackendError> {
        self.receiver.lock().await.close();
        Ok(())
    }
}
