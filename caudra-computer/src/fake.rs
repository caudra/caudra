//! An in-memory backend for tests: computers change state as real ones do, commands replay the
//! output a test gave them, terminals echo their input, and files live in a map.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::backend::{
    BackendError, Command, ComputerBackend, ComputerInfo, ComputerState, CreateSpec, ExecEvent,
    ExecRun, ExecSpec, ImageInfo, JobSummary, PtyAttachment, PtyEvent, PtyJob, PtySize, PtySpec,
};

pub const BACKEND_KIND: &str = "fake";
pub const UNKNOWN_COMMAND_EXIT: i32 = 127;
pub const UNKNOWN_COMMAND_STDERR: &str = "fake backend: no output was set for this command\n";
pub const FAILED_CREATE: &str = "fake backend: create failed as the test asked";
const NO_SUCH_FILE: &str = "fake backend: no such file";

/// The output a command replays.
#[derive(Debug, Clone, Default)]
pub struct CannedExec {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

#[derive(Default)]
pub struct FakeBackend {
    inner: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    computers: BTreeMap<String, FakeComputer>,
    commands: HashMap<Command, CannedExec>,
    images: HashMap<String, ImageInfo>,
    fail_next_create: bool,
    next_job: u64,
}

struct FakeComputer {
    state: ComputerState,
    image: String,
    files: BTreeMap<String, Bytes>,
    jobs: BTreeMap<String, Arc<FakeJob>>,
}

impl FakeBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_exec(&self, command: Command, output: CannedExec) {
        self.state().commands.insert(command, output);
    }

    pub fn add_image(&self, reference: &str, image: ImageInfo) {
        self.state().images.insert(reference.to_owned(), image);
    }

    pub fn fail_next_create(&self) {
        self.state().fail_next_create = true;
    }

    /// Drops a computer as if the backend lost it.
    pub fn forget(&self, name: &str) {
        self.state().computers.remove(name);
    }

    pub fn image_of(&self, name: &str) -> Option<String> {
        self.state()
            .computers
            .get(name)
            .map(|computer| computer.image.clone())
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

    async fn create(&self, spec: &CreateSpec) -> Result<ComputerInfo, BackendError> {
        let mut state = self.state();
        if std::mem::take(&mut state.fail_next_create) {
            return Err(BackendError::Runtime(FAILED_CREATE.to_owned()));
        }
        if state.computers.contains_key(&spec.name) {
            return Err(BackendError::AlreadyExists(spec.name.clone()));
        }
        state.computers.insert(
            spec.name.clone(),
            FakeComputer {
                state: ComputerState::Running,
                image: spec.image.clone(),
                files: BTreeMap::new(),
                jobs: BTreeMap::new(),
            },
        );
        Ok(ComputerInfo {
            name: spec.name.clone(),
            state: ComputerState::Running,
        })
    }

    async fn start(&self, name: &str) -> Result<(), BackendError> {
        self.set_state(name, ComputerState::Running)
    }

    async fn stop(&self, name: &str) -> Result<(), BackendError> {
        let mut state = self.state();
        let computer = state
            .computers
            .get_mut(name)
            .ok_or_else(|| BackendError::NotFound(name.to_owned()))?;
        computer.state = ComputerState::Stopped;
        computer.jobs.clear();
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
                stdout: Vec::new(),
                stderr: UNKNOWN_COMMAND_STDERR.as_bytes().to_vec(),
                code: UNKNOWN_COMMAND_EXIT,
            });
        let mut events = VecDeque::new();
        if !output.stdout.is_empty() {
            events.push_back(ExecEvent::Stdout(output.stdout.into()));
        }
        if !output.stderr.is_empty() {
            events.push_back(ExecEvent::Stderr(output.stderr.into()));
        }
        events.push_back(ExecEvent::Exited(output.code));
        Ok(Box::new(FakeRun(events)))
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
            output: Mutex::default(),
            viewers: Mutex::default(),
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
        let job =
            self.with_running(name, |computer| {
                computer.jobs.get(job).cloned().ok_or_else(|| {
                    BackendError::Invalid(format!("no job `{job}` runs in `{name}`"))
                })
            })?;
        Ok(Box::new(job.attach(replay_bytes)))
    }

    async fn jobs(&self, name: &str) -> Result<Vec<JobSummary>, BackendError> {
        self.with_running(name, |computer| {
            Ok(computer
                .jobs
                .iter()
                .map(|(id, job)| JobSummary {
                    id: id.clone(),
                    command: job.command.clone(),
                    tty: true,
                    running: true,
                })
                .collect())
        })
    }

    async fn read_file(&self, name: &str, path: &str) -> Result<Bytes, BackendError> {
        self.with_running(name, |computer| {
            computer
                .files
                .get(path)
                .cloned()
                .ok_or_else(|| BackendError::Runtime(format!("{NO_SUCH_FILE}: {path}")))
        })
    }

    async fn write_file(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
    ) -> Result<(), BackendError> {
        self.with_running(name, |computer| {
            computer
                .files
                .insert(path.to_owned(), Bytes::copy_from_slice(contents));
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
        let contents = self.read_file(name, guest).await?;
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

    async fn logs(&self, name: &str, _tail: usize) -> Result<Vec<Bytes>, BackendError> {
        self.info(name).await.map(|_| Vec::new())
    }
}

struct FakeRun(VecDeque<ExecEvent>);

#[async_trait]
impl ExecRun for FakeRun {
    async fn next(&mut self) -> Result<Option<ExecEvent>, BackendError> {
        Ok(self.0.pop_front())
    }
}

struct FakeJob {
    command: Vec<String>,
    output: Mutex<Vec<u8>>,
    viewers: Mutex<Vec<UnboundedSender<Bytes>>>,
}

impl FakeJob {
    fn attach(self: &Arc<Self>, replay_bytes: usize) -> FakeAttachment {
        let (sender, receiver) = unbounded_channel();
        let output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        let replay = &output[output.len().saturating_sub(replay_bytes)..];
        if !replay.is_empty() {
            let _ = sender.send(Bytes::copy_from_slice(replay));
        }
        self.viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(sender);
        FakeAttachment {
            job: Arc::clone(self),
            receiver: tokio::sync::Mutex::new(receiver),
        }
    }

    fn echo(&self, input: &[u8]) {
        self.output
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(input);
        let chunk = Bytes::copy_from_slice(input);
        self.viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|viewer| viewer.send(chunk.clone()).is_ok());
    }
}

struct FakeAttachment {
    job: Arc<FakeJob>,
    receiver: tokio::sync::Mutex<UnboundedReceiver<Bytes>>,
}

#[async_trait]
impl PtyAttachment for FakeAttachment {
    async fn write(&self, input: &[u8]) -> Result<(), BackendError> {
        self.job.echo(input);
        Ok(())
    }

    async fn resize(&self, _size: &PtySize) -> Result<(), BackendError> {
        Ok(())
    }

    async fn recv(&self) -> Result<Option<PtyEvent>, BackendError> {
        Ok(self
            .receiver
            .lock()
            .await
            .recv()
            .await
            .map(PtyEvent::Output))
    }

    async fn detach(&self) -> Result<(), BackendError> {
        self.receiver.lock().await.close();
        Ok(())
    }
}
