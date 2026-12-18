//! Computers as microsandbox VMs, kept in Caudra's private home through an explicit context, so
//! neither `MSB_HOME` nor the user's own `~/.microsandbox` settings take part.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use bytes::Bytes;
use caudra_config::computers::ComputerNetwork;
use microsandbox::jobs::{JobEvent, JobReplay};
use microsandbox::logs::LogOptions;
use microsandbox::protocol::exec::{ExecFailed, ExecFailureKind};
use microsandbox::sandbox::{
    ExecOptionsBuilder, FsEntryKind, FsMetadata, FsOpenOptions, MAX_SANDBOX_LIST_LIMIT,
    PortProtocol, PublishedPortKey, SandboxStatus,
};
use microsandbox::{
    Context, ExecEvent as SdkExecEvent, ExecHandle, Image, JobAttachment, JobError, LocalContext,
    MicrosandboxError, Sandbox, Sandboxes,
};
use microsandbox_image::Reference;
use thiserror::Error;

use crate::backend::{
    BackendError, ComputerBackend, ComputerInfo, ComputerState, CreateSpec, ExecEvent, ExecRun,
    ExecSpec, FileRead, FileSlice, ImageInfo, JobSummary, LogTail, ProcessSpec, PtyAttachment,
    PtyEvent, PtyJob, PtySize, PtySpec, PublishedPort,
};
use crate::runtime::home::{self, HomeError};
use crate::runtime::kernel::{self, KernelError, KernelOffer, KernelStatus};

pub const BACKEND_KIND: &str = "microsandbox";
/// Never created: naming it keeps `~/.microsandbox/config.json` and `MSB_CONFIG_PATH` out.
const CONFIG_FILE: &str = "config.json";
const CAPACITY_LOCK_FILE: &str = "caudra-capacity.lock";
const MIB_PER_GIB: u32 = 1024;
/// Where the SDK publishes a port unless told otherwise.
const PUBLISHED_HOST: &str = "127.0.0.1";
/// Files Caudra hands a guest hold secrets, readable by root alone.
const GUEST_FILE_MODE: u32 = 0o600;
const EMPTY_TERMINAL: &str = "a terminal needs at least one row and one column";
/// The most log entries one read holds in memory, whatever its byte budget.
const MAX_LOG_ENTRIES: usize = 4096;
/// How the host's OS words a port another process holds, for an SDK error that carries neither
/// an `errno` nor an `io::Error`.
const ADDRESS_IN_USE: &str = "Address already in use";
/// How microsandbox words a directory above its storage that it refuses, and what comes before
/// the directory's path.
const PATH_SUBSTITUTION: &str = " permits path substitution";
const ANCESTOR: &str = "ancestor ";
const GROUP_OR_WORLD_WRITE: u32 = 0o022;
const PERMISSION_BITS: u32 = 0o7777;
/// The sticky bit with world write: a directory every account shares, as `/tmp` is.
const SHARED_DIRECTORY: u32 = 0o1002;

#[derive(Debug, Error)]
pub enum OpenError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error("computers need their guest kernel, which is not installed yet")]
    KernelMissing(KernelOffer),
    #[error("cannot open the computers directory {}: {source}", home.display())]
    Context {
        home: PathBuf,
        #[source]
        source: MicrosandboxError,
    },
    #[error(transparent)]
    Exposed(#[from] ExposedDirectory),
}

/// A directory above the computers' storage that other accounts may write in, so one of them
/// could swap what lies below it.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "computers refuse to keep files below {path}, whose mode {mode:04o} lets other accounts write in it. {}",
    fix(.path, *.mode)
)]
pub struct ExposedDirectory {
    pub path: String,
    pub mode: u32,
}

/// How to protect the computers' files below `path`: a shared directory such as `/tmp`, sticky
/// and open to everyone by design, stays so, and Caudra's data directory moves out of it.
fn fix(path: &str, mode: u32) -> String {
    match mode & SHARED_DIRECTORY == SHARED_DIRECTORY {
        true => format!(
            "{path} is meant for every account to share, so point XDG_DATA_HOME at a directory only you can write"
        ),
        false => format!("Remove group and world write, for example with `chmod g-w,o-w {path}`"),
    }
}

impl ExposedDirectory {
    /// The directory microsandbox's refusal `message` names, when its mode now lets the group or
    /// others write in it.
    fn named_in(message: &str) -> Option<Self> {
        let before = &message[..message.find(PATH_SUBSTITUTION)?];
        let path = before[before.rfind(ANCESTOR)? + ANCESTOR.len()..].trim_matches('`');
        let mode = fs::symlink_metadata(path).ok()?.mode() & PERMISSION_BITS;
        (mode & GROUP_OR_WORLD_WRITE != 0).then(|| Self {
            path: path.to_owned(),
            mode,
        })
    }
}

pub struct MicrosandboxBackend {
    context: LocalContext,
    sandboxes: Sandboxes,
    capacity_lock: PathBuf,
}

impl MicrosandboxBackend {
    /// Opens the backend in `<data dir>/msb`.
    pub fn open() -> Result<Self, OpenError> {
        Self::open_in(home::resolve()?)
    }

    /// Opens the backend in `home`, refusing a home too long for its sockets and one without a
    /// kernel. [`OpenError::KernelMissing`] carries the download to offer the user.
    pub fn open_in(home: PathBuf) -> Result<Self, OpenError> {
        let home = home::check_length(home)?;
        if let KernelStatus::Missing(offer) = kernel::status(&home)? {
            return Err(OpenError::KernelMissing(offer));
        }
        let capacity_lock = home.join(CAPACITY_LOCK_FILE);
        let context = LocalContext::builder()
            .home(&home)
            .config_path(home.join(CONFIG_FILE))
            .build()
            .map_err(
                |source| match ExposedDirectory::named_in(&source.to_string()) {
                    Some(exposed) => OpenError::Exposed(exposed),
                    None => OpenError::Context { home, source },
                },
            )?;
        let sandboxes = context.sandboxes();
        Ok(Self {
            context,
            sandboxes,
            capacity_lock,
        })
    }

    async fn sandbox(&self, name: &str) -> Result<Sandbox, BackendError> {
        self.sandboxes.get(name).await.map_err(backend_error)
    }

    /// The SDK starts a stopped sandbox for a command, owned by this process; only a running
    /// one may take commands.
    async fn running(&self, name: &str) -> Result<Sandbox, BackendError> {
        let sandbox = self.sandbox(name).await?;
        if !state(sandbox.status().await.map_err(backend_error)?).is_up() {
            return Err(BackendError::NotRunning(name.to_owned()));
        }
        Ok(sandbox)
    }
}

#[async_trait]
impl ComputerBackend for MicrosandboxBackend {
    fn kind(&self) -> &'static str {
        BACKEND_KIND
    }

    fn capacity_lock(&self) -> Option<&Path> {
        Some(&self.capacity_lock)
    }

    async fn create(&self, spec: &CreateSpec) -> Result<ComputerInfo, BackendError> {
        let mut builder = self
            .sandboxes
            .builder(&spec.name)
            .image(spec.image.as_str())
            .root_disk(spec.disk_gib.saturating_mul(MIB_PER_GIB))
            .cpus(spec.cpus)
            .memory(spec.memory_mib);
        if spec.network == ComputerNetwork::None {
            builder = builder.disable_network();
        }
        for port in &spec.ports {
            builder = builder.port(port.host, port.guest);
        }
        for (key, value) in &spec.env {
            builder = builder.env(key, value);
        }
        if !spec.files.is_empty() {
            builder = builder.patch(|patches| {
                spec.files.iter().fold(patches, |patches, file| {
                    patches.copy_file(&file.host, &file.guest, Some(GUEST_FILE_MODE), true)
                })
            });
        }
        let sandbox = builder.create_detached().await.map_err(backend_error)?;
        info_of(&sandbox).await
    }

    async fn start(&self, name: &str) -> Result<(), BackendError> {
        self.sandboxes
            .start_detached(name)
            .await
            .map(drop)
            .map_err(backend_error)
    }

    async fn stop(&self, name: &str) -> Result<(), BackendError> {
        let sandbox = self.sandbox(name).await?;
        if !state(sandbox.status().await.map_err(backend_error)?).is_up() {
            return Ok(());
        }
        sandbox.stop().await.map_err(backend_error)
    }

    async fn move_port(
        &self,
        name: &str,
        port: PublishedPort,
        to: u16,
    ) -> Result<(), BackendError> {
        let published = PublishedPortKey {
            host_bind: PUBLISHED_HOST.to_owned(),
            host_port: port.host,
            protocol: PortProtocol::Tcp,
        };
        self.sandbox(name)
            .await?
            .modify()
            .remove_port(published)
            .port(to, port.guest)
            .next_start()
            .apply()
            .await
            .map(drop)
            .map_err(backend_error)
    }

    async fn remove(&self, name: &str) -> Result<(), BackendError> {
        self.sandboxes.remove(name).await.map_err(backend_error)
    }

    async fn info(&self, name: &str) -> Result<ComputerInfo, BackendError> {
        info_of(&self.sandbox(name).await?).await
    }

    async fn list(&self) -> Result<Vec<ComputerInfo>, BackendError> {
        let mut computers = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .sandboxes
                .list_with(|list| {
                    let list = list.limit(MAX_SANDBOX_LIST_LIMIT);
                    match cursor.take() {
                        Some(cursor) => list.cursor(cursor),
                        None => list,
                    }
                })
                .await
                .map_err(backend_error)?;
            for sandbox in &page.sandboxes {
                computers.push(info_of(sandbox).await?);
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(computers),
            }
        }
    }

    async fn exec(&self, name: &str, spec: &ExecSpec) -> Result<Box<dyn ExecRun>, BackendError> {
        let sandbox = self.running(name).await?;
        let (program, args) = spec.command.program_and_args()?;
        let handle = sandbox
            .exec_stream_with(program, |options| {
                let options = process_options(options.args(args), &spec.process);
                match spec.timeout {
                    Some(timeout) => options.timeout(timeout),
                    None => options,
                }
            })
            .await
            .map_err(backend_error)?;
        Ok(Box::new(MicrosandboxRun {
            handle,
            exited: false,
        }))
    }

    async fn start_pty(&self, name: &str, spec: &PtySpec) -> Result<PtyJob, BackendError> {
        if spec.size.rows == 0 || spec.size.cols == 0 {
            return Err(BackendError::Invalid(EMPTY_TERMINAL.to_owned()));
        }
        let sandbox = self.running(name).await?;
        let (program, args) = spec.command.program_and_args()?;
        let job = sandbox
            .exec_detached_with(program, |options| {
                process_options(options.args(args), &spec.process).tty(true)
            })
            .await
            .map_err(job_error)?;
        let attachment = MicrosandboxAttachment(job.attach().await.map_err(job_error)?);
        attachment.resize(&spec.size).await?;
        Ok(PtyJob {
            id: job.id().to_string(),
            attachment: Box::new(attachment),
        })
    }

    async fn attach_pty(
        &self,
        name: &str,
        job: &str,
        replay_bytes: usize,
    ) -> Result<Box<dyn PtyAttachment>, BackendError> {
        let job = self
            .running(name)
            .await?
            .get_job(job)
            .await
            .map_err(job_error)?;
        let replay = match replay_bytes {
            0 => JobReplay::None,
            max_bytes => JobReplay::Recent { max_bytes },
        };
        let attachment = job
            .attach_with(|options| options.replay(replay))
            .await
            .map_err(job_error)?;
        Ok(Box::new(MicrosandboxAttachment(attachment)))
    }

    async fn jobs(&self, name: &str) -> Result<Vec<JobSummary>, BackendError> {
        let page = self
            .sandbox(name)
            .await?
            .list_jobs()
            .await
            .map_err(job_error)?;
        Ok(page
            .items
            .into_iter()
            .map(|job| JobSummary {
                id: job.id.to_string(),
                running: job.state.is_active(),
                command: job.command,
                tty: job.tty,
            })
            .collect())
    }

    /// Reads `length` bytes at `offset` through one open handle, checking the path and then the
    /// opened object are a regular file, so a page costs its own length whatever the file's size.
    async fn read_file(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
    ) -> Result<FileSlice, BackendError> {
        let sandbox = self.running(name).await?;
        let fs = sandbox.fs();
        regular_file(path, &fs.stat(path).await.map_err(backend_error)?)?;
        let options = FsOpenOptions {
            read: true,
            ..FsOpenOptions::default()
        };
        let handle = fs.open_file(path, options).await.map_err(backend_error)?;
        let read_handle = async {
            let metadata = fs.stat_handle(&handle).await.map_err(backend_error)?;
            regular_file(path, &metadata)?;
            read.check(path, metadata.size)?;
            let bytes = fs
                .read_handle(&handle, read.offset, Some(read.length as u64))
                .await
                .map_err(backend_error)?;
            Ok(FileSlice {
                bytes: bytes.slice(..bytes.len().min(read.length)),
                size: metadata.size,
            })
        }
        .await;
        let closed = fs.close_handle(handle).await.map_err(backend_error);
        let slice = read_handle?;
        closed?;
        Ok(slice)
    }

    async fn write_file(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
    ) -> Result<(), BackendError> {
        let sandbox = self.running(name).await?;
        sandbox
            .fs()
            .write(path, contents)
            .await
            .map_err(backend_error)
    }

    async fn copy_from_host(
        &self,
        name: &str,
        host: &Path,
        guest: &str,
    ) -> Result<(), BackendError> {
        let sandbox = self.running(name).await?;
        sandbox
            .fs()
            .copy_from_host(host, guest)
            .await
            .map_err(backend_error)
    }

    async fn copy_to_host(&self, name: &str, guest: &str, host: &Path) -> Result<(), BackendError> {
        let sandbox = self.running(name).await?;
        sandbox
            .fs()
            .copy_to_host(guest, host)
            .await
            .map_err(backend_error)
    }

    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo, BackendError> {
        let detail =
            match Image::inspect_local(&self.context, &stored_reference(reference)).await {
                Err(MicrosandboxError::ImageNotFound(_)) => {
                    Image::inspect_local(&self.context, reference).await
                }
                inspected => inspected,
            }
            .map_err(backend_error)?;
        let config = detail.config;
        let command = config
            .iter()
            .flat_map(|config| [&config.entrypoint, &config.cmd])
            .flatten()
            .flatten()
            .cloned()
            .collect();
        let labels = config
            .and_then(|config| config.labels)
            .and_then(|labels| match labels {
                serde_json::Value::Object(labels) => Some(labels),
                _ => None,
            })
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, value)| match value {
                serde_json::Value::String(value) => Some((key, value)),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        Ok(ImageInfo {
            digest: detail.handle.manifest_digest().map(str::to_owned),
            labels,
            command,
        })
    }

    async fn load_image(&self, archive: &Path) -> Result<Vec<String>, BackendError> {
        let images = Image::load_local(&self.context, archive, Vec::new())
            .await
            .map_err(backend_error)?;
        Ok(images
            .iter()
            .map(|image| image.reference().to_owned())
            .collect())
    }

    async fn logs(&self, name: &str, max_bytes: usize) -> Result<LogTail, BackendError> {
        let tail = max_bytes.min(MAX_LOG_ENTRIES);
        let options = LogOptions {
            tail: Some(tail),
            ..LogOptions::default()
        };
        let chunks: Vec<Bytes> = self
            .sandbox(name)
            .await?
            .logs(&options)
            .await
            .map_err(backend_error)?
            .into_iter()
            .map(|entry| entry.data)
            .collect();
        let older = chunks.len() >= tail;
        Ok(LogTail::of(&chunks, max_bytes, older))
    }
}

struct MicrosandboxRun {
    handle: ExecHandle,
    exited: bool,
}

#[async_trait]
impl ExecRun for MicrosandboxRun {
    async fn next(&mut self) -> Result<Option<ExecEvent>, BackendError> {
        if self.exited {
            return Ok(None);
        }
        while let Some(event) = self.handle.recv().await {
            match event {
                SdkExecEvent::Stdout(chunk) => return Ok(Some(ExecEvent::Stdout(chunk))),
                SdkExecEvent::Stderr(chunk) => return Ok(Some(ExecEvent::Stderr(chunk))),
                SdkExecEvent::Exited { code } => {
                    self.exited = true;
                    self.handle.wait().await.map_err(backend_error)?;
                    return Ok(Some(ExecEvent::Exited(code)));
                }
                SdkExecEvent::Failed(failure) => {
                    return Err(BackendError::SpawnFailed(spawn_failure(&failure)));
                }
                SdkExecEvent::Started { .. } | SdkExecEvent::StdinError(_) => {}
            }
        }
        Err(BackendError::Runtime(
            "the command's output ended before it exited".to_owned(),
        ))
    }

    async fn kill(&mut self) -> Result<(), BackendError> {
        self.handle.kill().await.map_err(backend_error)
    }
}

struct MicrosandboxAttachment(JobAttachment);

#[async_trait]
impl PtyAttachment for MicrosandboxAttachment {
    async fn write(&self, input: &[u8]) -> Result<(), BackendError> {
        self.0.write_stdin(input).await.map_err(job_error)
    }

    async fn resize(&self, size: &PtySize) -> Result<(), BackendError> {
        self.0.resize(size.rows, size.cols).await.map_err(job_error)
    }

    async fn recv(&self) -> Result<Option<PtyEvent>, BackendError> {
        loop {
            match self.0.recv().await.map_err(job_error)? {
                Some(JobEvent::Output(entry)) => return Ok(Some(PtyEvent::Output(entry.data))),
                Some(JobEvent::Completed(info)) => {
                    return Ok(Some(PtyEvent::Exited(info.exit_code)));
                }
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    async fn detach(&self) -> Result<(), BackendError> {
        self.0.detach().await.map_err(job_error)
    }
}

fn process_options(options: ExecOptionsBuilder, process: &ProcessSpec) -> ExecOptionsBuilder {
    let mut options = options;
    if let Some(cwd) = &process.cwd {
        options = options.cwd(cwd);
    }
    if let Some(user) = &process.user {
        options = options.user(user);
    }
    for (key, value) in &process.env {
        options = options.env(key, value);
    }
    options
}

async fn info_of(sandbox: &Sandbox) -> Result<ComputerInfo, BackendError> {
    let info = sandbox.info().await.map_err(backend_error)?;
    Ok(ComputerInfo {
        name: info.name,
        state: state(info.status),
    })
}

fn state(status: SandboxStatus) -> ComputerState {
    match status {
        SandboxStatus::Starting => ComputerState::Starting,
        SandboxStatus::Running | SandboxStatus::Draining => ComputerState::Running,
        SandboxStatus::Paused => ComputerState::Paused,
        SandboxStatus::Created | SandboxStatus::Stopped => ComputerState::Stopped,
        SandboxStatus::Crashed => ComputerState::Crashed,
    }
}

/// The SDK records a pulled image under its normalized reference, `docker.io/library/ubuntu:24.04`
/// for `ubuntu:24.04`, and a loaded archive under the reference the archive names.
fn stored_reference(reference: &str) -> String {
    reference
        .parse::<Reference>()
        .map_or_else(|_| reference.to_owned(), |parsed| parsed.to_string())
}

fn regular_file(path: &str, metadata: &FsMetadata) -> Result<(), BackendError> {
    match metadata.kind {
        FsEntryKind::File => Ok(()),
        _ => Err(BackendError::NotAFile(path.to_owned())),
    }
}

fn backend_error(error: MicrosandboxError) -> BackendError {
    match error {
        MicrosandboxError::SandboxNotFound(name) => BackendError::NotFound(name),
        MicrosandboxError::SandboxAlreadyExists(name) => BackendError::AlreadyExists(name),
        MicrosandboxError::SandboxNotRunning(name) => BackendError::NotRunning(name),
        MicrosandboxError::SandboxStillRunning(name) => BackendError::StillRunning(name),
        MicrosandboxError::ImageNotFound(reference) => BackendError::ImageNotFound(reference),
        MicrosandboxError::ExecTimeout(limit) => BackendError::TimedOut(limit),
        MicrosandboxError::ExecFailed(failure) => {
            BackendError::SpawnFailed(spawn_failure(&failure))
        }
        MicrosandboxError::BootStart { err, .. } if err.errno == Some(libc::EADDRINUSE) => {
            BackendError::AddressInUse
        }
        MicrosandboxError::Io(error) if error.kind() == io::ErrorKind::AddrInUse => {
            BackendError::AddressInUse
        }
        other => {
            let text = other.to_string();
            if text.contains(ADDRESS_IN_USE) {
                return BackendError::AddressInUse;
            }
            match ExposedDirectory::named_in(&text) {
                Some(exposed) => BackendError::Runtime(exposed.to_string()),
                None => BackendError::Runtime(text),
            }
        }
    }
}

/// Why a command did not start, told by its kind and `errno` alone, since the message the guest's
/// agent wrote is the guest's own text.
fn spawn_failure(failure: &ExecFailed) -> String {
    let kind = match failure.kind {
        ExecFailureKind::NotFound => "the program was not found",
        ExecFailureKind::PermissionDenied => "permission to run it was denied",
        ExecFailureKind::NotExecutable => "the file cannot be run",
        ExecFailureKind::BadCwd => "its working directory is unusable",
        ExecFailureKind::BadArgs => "its arguments or environment are invalid",
        ExecFailureKind::ResourceLimit => "a resource limit stopped it",
        ExecFailureKind::UserSetupFailed => "its user could not be set up",
        ExecFailureKind::OutOfMemory => "the computer is out of memory",
        ExecFailureKind::PtySetupFailed => "its terminal could not be set up",
        ExecFailureKind::Other => "it failed to start",
    };
    match failure.errno {
        Some(errno) => format!("{kind} (errno {errno})"),
        None => kind.to_owned(),
    }
}

fn job_error(error: JobError) -> BackendError {
    match error {
        JobError::Sandbox(error) => backend_error(error),
        other => BackendError::Runtime(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{ExposedDirectory, stored_reference};

    const SHARED_MODE: u32 = 0o777;
    const PRIVATE_MODE: u32 = 0o755;
    const FIX: &str = "chmod g-w,o-w";
    const STICKY_SHARED_MODE: u32 = 0o1777;
    const MOVE: &str = "point XDG_DATA_HOME at";

    #[test_case("ubuntu:24.04", "docker.io/library/ubuntu:24.04"; "docker_hub_short_name")]
    #[test_case("ghcr.io/caudra/computer-dev-ubuntu:latest", "ghcr.io/caudra/computer-dev-ubuntu:latest"; "registry_reference")]
    fn stored_reference_matches_what_a_pull_records(reference: &str, expected: &str) {
        assert_eq!(stored_reference(reference), expected);
    }

    #[test_case("catalog ancestor {} permits path substitution; use a storage root protected from other accounts", SHARED_MODE, Some(FIX) ; "the_catalog")]
    #[test_case("secret store ancestor `{}` permits path substitution; use a storage root protected from other accounts", SHARED_MODE, Some(FIX) ; "the_secret_store")]
    #[test_case("catalog ancestor {} permits path substitution", STICKY_SHARED_MODE, Some(MOVE) ; "a_directory_shared_like_tmp")]
    #[test_case("catalog ancestor {} permits path substitution", PRIVATE_MODE, None ; "a_directory_refused_for_its_owner")]
    #[test_case("catalog directory {} changed", SHARED_MODE, None ; "another_refusal")]
    fn a_refused_ancestor_is_named_with_its_mode_and_the_fix(
        template: &str,
        mode: u32,
        fix: Option<&str>,
    ) {
        let home = TempDir::new().unwrap();
        let shared = home.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, Permissions::from_mode(mode)).unwrap();
        let path = shared.display().to_string();

        let exposed = ExposedDirectory::named_in(&template.replace("{}", &path));

        assert_eq!(exposed.is_some(), fix.is_some(), "{exposed:?}");
        if let (Some(exposed), Some(fix)) = (exposed, fix) {
            assert_eq!((exposed.path.as_str(), exposed.mode), (path.as_str(), mode));
            let message = exposed.to_string();
            assert!(message.contains(&format!("{mode:04o}")), "{message}");
            assert!(message.contains(fix), "{message}");
        }
    }
}
