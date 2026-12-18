//! An in-memory backend for tests: computers change state as real ones do, commands replay the
//! output a test gave them, terminals echo their input until an `exit` line or a stop ends them,
//! and files live in a map.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::backend::{
    BackendError, Command, ComputerBackend, ComputerInfo, ComputerState, CreateSpec, ExecEvent,
    ExecRun, ExecSpec, FileRead, FileSlice, ImageInfo, JobSummary, LogTail, PtyAttachment,
    PtyEvent, PtyJob, PtySize, PtySpec, PublishedPort,
};

pub const BACKEND_KIND: &str = "fake";
pub const UNKNOWN_COMMAND_EXIT: i32 = 127;
pub const UNKNOWN_COMMAND_STDERR: &str = "fake backend: no output was set for this command\n";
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
#[derive(Debug, Clone)]
pub enum FakeFile {
    Regular(Bytes),
    /// A device, socket or directory.
    Special,
    /// A file of this many bytes, which a read past the size check fails on.
    Huge(u64),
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
    computers: BTreeMap<String, FakeComputer>,
    commands: HashMap<Command, CannedExec>,
    images: HashMap<String, ImageInfo>,
    /// Images a create pulls, which no inspect finds before that.
    remote_images: HashMap<String, ImageInfo>,
    /// Every create asked for, in order, the failed ones too.
    creates: Vec<CreateSpec>,
    fail_next_create: bool,
    /// How many starts to come find a published port taken, as if another process held it.
    taken_starts: usize,
    fail_next_move: bool,
    next_job: u64,
}

struct FakeComputer {
    state: ComputerState,
    spec: CreateSpec,
    files: BTreeMap<String, FakeFile>,
    jobs: BTreeMap<String, Arc<FakeJob>>,
}

impl FakeComputer {
    fn end_jobs(&mut self) {
        for job in mem::take(&mut self.jobs).into_values() {
            job.end(None);
        }
    }
}

impl FakeBackend {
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

    /// Makes the next `starts` starts find a published port taken.
    pub fn take_ports_at_start(&self, starts: usize) {
        self.state().taken_starts = starts;
    }

    pub fn fail_next_move(&self) {
        self.state().fail_next_move = true;
    }

    /// Drops a computer as if the backend lost it.
    pub fn forget(&self, name: &str) {
        if let Some(mut computer) = self.state().computers.remove(name) {
            computer.end_jobs();
        }
    }

    /// Puts `file` at `path` in a running computer.
    pub fn put_file(&self, name: &str, path: &str, file: FakeFile) -> Result<(), BackendError> {
        self.with_running(name, |computer| {
            computer.files.insert(path.to_owned(), file);
            Ok(())
        })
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
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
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

    fn set_state(&self, name: &str, state: ComputerState) -> Result<(), BackendError> {
        self.state()
            .computers
            .get_mut(name)
            .map(|computer| computer.state = state)
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))
    }
}

#[async_trait]
impl ComputerBackend for FakeBackend {
    fn kind(&self) -> &'static str {
        BACKEND_KIND
    }

    fn capacity_lock(&self) -> Option<&Path> {
        self.capacity_lock.as_deref()
    }

    async fn create(&self, spec: &CreateSpec) -> Result<ComputerInfo, BackendError> {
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
        state.computers.insert(
            spec.name.clone(),
            FakeComputer {
                state: ComputerState::Running,
                spec: spec.clone(),
                files,
                jobs: BTreeMap::new(),
            },
        );
        Ok(ComputerInfo {
            name: spec.name.clone(),
            state: ComputerState::Running,
        })
    }

    async fn start(&self, name: &str) -> Result<(), BackendError> {
        {
            let mut state = self.state();
            if state.taken_starts > 0 {
                state.taken_starts -= 1;
                return Err(BackendError::AddressInUse);
            }
        }
        self.set_state(name, ComputerState::Running)
    }

    async fn stop(&self, name: &str) -> Result<(), BackendError> {
        let mut state = self.state();
        let computer = state
            .computers
            .get_mut(name)
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))?;
        computer.state = ComputerState::Stopped;
        computer.end_jobs();
        Ok(())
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
                state.computers.remove(name);
                Ok(())
            }
        }
    }

    async fn info(&self, name: &str) -> Result<ComputerInfo, BackendError> {
        self.state()
            .computers
            .get(name)
            .map(|computer| ComputerInfo {
                name: name.to_owned(),
                state: computer.state,
            })
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))
    }

    async fn list(&self) -> Result<Vec<ComputerInfo>, BackendError> {
        Ok(self
            .state()
            .computers
            .iter()
            .map(|(name, computer)| ComputerInfo {
                name: name.clone(),
                state: computer.state,
            })
            .collect())
    }

    async fn exec(&self, name: &str, spec: &ExecSpec) -> Result<Box<dyn ExecRun>, BackendError> {
        self.with_running(name, |_| Ok(()))?;
        spec.command.program_and_args()?;
        let output = self
            .state()
            .commands
            .get(&spec.command)
            .cloned()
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
        self.execs.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeRun {
            events,
            hangs: output.hangs,
            kills: Arc::clone(&self.kills),
        }))
    }

    async fn start_pty(&self, name: &str, spec: &PtySpec) -> Result<PtyJob, BackendError> {
        let (program, args) = spec.command.program_and_args()?;
        let command = std::iter::once(program)
            .chain(args)
            .map(str::to_owned)
            .collect();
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
    ) -> Result<FileSlice, BackendError> {
        let file = self.with_running(name, |computer| {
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
    ) -> Result<(), BackendError> {
        self.with_running(name, |computer| {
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
        self.write_file(name, guest, &contents).await
    }

    async fn copy_to_host(&self, name: &str, guest: &str, host: &Path) -> Result<(), BackendError> {
        let whole = FileRead {
            offset: 0,
            length: usize::MAX,
            max_size: None,
        };
        let contents = self.read_file(name, guest, whole).await?.bytes;
        std::fs::write(host, contents).map_err(|error| BackendError::Runtime(error.to_string()))
    }

    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo, BackendError> {
        self.state()
            .images
            .get(reference)
            .cloned()
            .ok_or_else(|| BackendError::ImageNotFound(reference.to_owned()))
    }

    async fn load_image(&self, archive: &Path) -> Result<Vec<String>, BackendError> {
        let reference = archive
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .ok_or_else(|| BackendError::Invalid("the archive has no file name".to_owned()))?;
        self.add_image(&reference, ImageInfo::default());
        Ok(vec![reference])
    }

    async fn logs(&self, name: &str, _max_bytes: usize) -> Result<LogTail, BackendError> {
        self.info(name).await.map(|_| LogTail::default())
    }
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
            None if self.hangs => std::future::pending().await,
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
