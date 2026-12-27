//! What Caudra needs from whatever runs its computers: their lifecycle, commands with streamed
//! output, terminals that outlive their viewers, files, and images.

use std::collections::BTreeMap;
use std::fmt;
use std::future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use caudra_storage::id::ComputerId;
use microsandbox_image::Reference;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;

use crate::firewall::Policy;
use crate::machine::{self, Machine};
use crate::microsandbox::node::{NodeLaunch, NodeProcess, NodeTransport};
use crate::progress::Report;
use crate::runtime::kvm::KvmError;

/// What a terminal in a computer runs: bash when the image has it, else sh, as a login shell.
pub const LOGIN_SHELL: &str =
    "if command -v bash >/dev/null; then exec bash -l; else exec sh -l; fi";
/// Typed into a [`LOGIN_SHELL`] to end it: Ctrl-U clears the line it holds, then `exit`. A
/// program that holds the terminal, such as an editor, takes it as input instead.
pub const END_SHELL: &[u8] = b"\x15exit\r";
const GUEST_SHELL: &str = "/bin/sh";
const SHELL_SCRIPT_FLAG: &str = "-c";
/// How many bytes a UTF-8 character continues for after its first.
const MAX_UTF8_CONTINUATION: usize = 3;
const MIB_PER_GIB: u32 = 1024;
const MAX_DISK_ID: usize = 64;
const SHA256_HEX: usize = 64;
const NO_TEMPLATES: &str = "this computer runtime does not support templates or copies";
const NO_FIREWALL: &str = "this computer runtime cannot change a computer's firewall";
const INVALID_PIN: &str = "a draft needs an image pinned to its SHA-256 digest";

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("no computer named `{0}` exists")]
    NotFound(String),
    #[error("a computer named `{0}` already exists")]
    AlreadyExists(String),
    #[error("computer `{0}` is not running; start it first")]
    NotRunning(String),
    #[error("computer `{0}` is running; stop it first")]
    StillRunning(String),
    #[error("image `{0}` is not on this machine")]
    ImageNotFound(String),
    #[error(
        "the registry refused image `{reference}`: it does not exist, or it is private (the registry said: {detail})"
    )]
    ImageRefused { reference: String, detail: String },
    #[error("the registry is rate-limiting pulls of image `{0}`; try again in a few minutes")]
    RegistryBusy(String),
    #[error("the command ran longer than {0:?} and was killed")]
    TimedOut(Duration),
    #[error("the command did not start: {0}")]
    SpawnFailed(String),
    #[error("{0}")]
    Invalid(String),
    #[error("`{0}` is not a regular file")]
    NotAFile(String),
    #[error("`{path}` holds {size} bytes, more than the {max} one call moves")]
    TooLarge { path: String, size: u64, max: u64 },
    #[error("a host port the computer publishes is taken by another process")]
    AddressInUse,
    #[error(transparent)]
    Kvm(KvmError),
    #[error("the computer runtime failed: {0}")]
    Runtime(String),
    #[error("the create of computer `{0}` was cancelled")]
    Cancelled(String),
}

impl BackendError {
    /// What kind of failure this is, in words that hold none of the guest's own text.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::AlreadyExists(_) => "already_exists",
            Self::NotRunning(_) => "not_running",
            Self::StillRunning(_) => "still_running",
            Self::ImageNotFound(_) => "image_not_found",
            Self::ImageRefused { .. } => "image_refused",
            Self::RegistryBusy(_) => "registry_busy",
            Self::TimedOut(_) => "timed_out",
            Self::SpawnFailed(_) => "spawn_failed",
            Self::Invalid(_) => "invalid",
            Self::NotAFile(_) => "not_a_file",
            Self::TooLarge { .. } => "too_large",
            Self::AddressInUse => "address_in_use",
            Self::Kvm(_) => "kvm",
            Self::Runtime(_) => "runtime",
            Self::Cancelled(_) => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerState {
    Starting,
    Running,
    Paused,
    Stopped,
    Crashed,
}

impl ComputerState {
    /// Whether the computer holds its CPUs and memory, which `max_running` counts.
    pub fn is_up(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Paused)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Crashed => "crashed",
        }
    }
}

/// What tells an operation that its caller gave up on it.
#[derive(Debug, Clone)]
pub struct Cancel(watch::Receiver<bool>);

/// Gives up on the operations its [`Cancel`] went to.
#[derive(Debug)]
pub struct Canceller(watch::Sender<bool>);

impl Cancel {
    pub fn new() -> (Canceller, Self) {
        let (sender, receiver) = watch::channel(false);
        (Canceller(sender), Self(receiver))
    }

    /// One no caller gives up on.
    pub fn never() -> Self {
        Self(watch::channel(false).1)
    }

    /// Ends once the caller gives up.
    pub async fn cancelled(&self) {
        let mut receiver = self.0.clone();
        if receiver.wait_for(|cancelled| *cancelled).await.is_err() {
            future::pending::<()>().await;
        }
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }
}

impl Canceller {
    pub fn cancel(&self) -> bool {
        !self.0.send_replace(true)
    }
}

/// A guest TCP port published on the host's loopback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedPort {
    pub host: u16,
    pub guest: u16,
}

#[derive(Debug, Clone)]
pub struct CreateSpec {
    pub name: String,
    pub image: String,
    pub cpus: u8,
    pub memory_mib: u32,
    pub disk_gib: u32,
    pub firewall: Option<Policy>,
    pub ports: Vec<PublishedPort>,
    pub env: Vec<(String, String)>,
    /// Host files copied into the guest's root filesystem before it first boots.
    pub files: Vec<GuestFile>,
}

/// A host file a computer gets at `guest`, owner-only, its contents never in the VM's config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFile {
    pub host: PathBuf,
    pub guest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerInfo {
    pub name: String,
    pub state: ComputerState,
    /// The size a running computer runs with now, which a change saved for its next start
    /// leaves behind.
    pub running: Option<Size>,
}

/// A computer's CPUs, memory and disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    pub cpus: u32,
    pub memory_mib: u32,
    pub disk_gib: u32,
}

impl fmt::Display for Size {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cpus = match self.cpus {
            1 => "1 CPU".to_owned(),
            cpus => format!("{cpus} CPUs"),
        };
        write!(
            formatter,
            "{cpus}, {} memory, {} GiB disk",
            memory(self.memory_mib),
            self.disk_gib
        )
    }
}

/// `memory_mib` in GiB when it is a whole number of them, else in MiB.
pub fn memory(memory_mib: u32) -> String {
    match memory_mib % MIB_PER_GIB {
        0 => format!("{} GiB", memory_mib / MIB_PER_GIB),
        _ => format!("{memory_mib} MiB"),
    }
}

/// A change of size. A field left `None` keeps its value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resize {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gib: Option<u32>,
}

impl Resize {
    pub fn is_empty(&self) -> bool {
        self.cpus.is_none() && self.memory_mib.is_none() && self.disk_gib.is_none()
    }

    /// `size` with this change made.
    pub fn applied_to(&self, size: &Size) -> Size {
        Size {
            cpus: self.cpus.unwrap_or(size.cpus),
            memory_mib: self.memory_mib.unwrap_or(size.memory_mib),
            disk_gib: self.disk_gib.unwrap_or(size.disk_gib),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeField {
    Cpus,
    MemoryMib,
    DiskGib,
}

/// When one changed field takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeEffect {
    Now,
    AfterRestart,
    NextStart,
}

/// What a change of size would do, as the backend plans it without making it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResizePlan {
    pub effects: Vec<(SizeField, ResizeEffect)>,
    /// Why the change cannot be made, in the backend's words.
    pub conflicts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Command {
    /// A program and its arguments, run without a shell.
    Argv(Vec<String>),
    /// A script for the guest's `/bin/sh -c`.
    Shell(String),
}

impl Command {
    /// The program and its arguments; a script runs under `/bin/sh -c`.
    pub fn program_and_args(&self) -> Result<(&str, Vec<&str>), BackendError> {
        match self {
            Self::Argv(argv) => match argv.split_first() {
                Some((program, args)) => Ok((program, args.iter().map(String::as_str).collect())),
                None => Err(BackendError::Invalid("the command is empty".to_owned())),
            },
            Self::Shell(script) => Ok((GUEST_SHELL, vec![SHELL_SCRIPT_FLAG, script])),
        }
    }
}

/// Where and as whom a command runs. Unset fields take the image's defaults.
#[derive(Debug, Clone, Default)]
pub struct ProcessSpec {
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub user: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExecSpec {
    pub command: Command,
    pub process: ProcessSpec,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtySize {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Debug, Clone)]
pub struct PtySpec {
    pub command: Command,
    pub process: ProcessSpec,
    pub size: PtySize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecEvent {
    Stdout(Bytes),
    Stderr(Bytes),
    Exited(i32),
}

/// A running command. Dropping it stops reading its output, not the command; [`ExecRun::kill`]
/// stops the command.
#[async_trait]
pub trait ExecRun: Send {
    /// The next output chunk, then `Exited` once, then `None`.
    async fn next(&mut self) -> Result<Option<ExecEvent>, BackendError>;
    async fn kill(&mut self) -> Result<(), BackendError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

/// The end of a computer's log, within a budget of bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogTail {
    pub bytes: Vec<u8>,
    /// Older output was left out.
    pub truncated: bool,
}

impl LogTail {
    /// The last `max_bytes` of `chunks`, oldest first, from the first whole UTF-8 character
    /// when the budget cut one. `older` says the chunks themselves leave older output out.
    pub fn of(chunks: &[Bytes], max_bytes: usize, older: bool) -> Self {
        let total: usize = chunks.iter().map(Bytes::len).sum();
        let mut skip = total.saturating_sub(max_bytes);
        let truncated = older || skip > 0;
        let mut bytes = Vec::with_capacity(total.min(max_bytes));
        for chunk in chunks {
            let kept = &chunk[skip.min(chunk.len())..];
            skip = skip.saturating_sub(chunk.len());
            bytes.extend_from_slice(kept);
        }
        if truncated {
            let continuing = bytes
                .iter()
                .take(MAX_UTF8_CONTINUATION)
                .take_while(|byte| is_utf8_continuation(**byte))
                .count();
            bytes.drain(..continuing);
        }
        Self { bytes, truncated }
    }
}

fn is_utf8_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

/// Reads a command to its end.
pub async fn collect(run: &mut dyn ExecRun) -> Result<ExecOutput, BackendError> {
    let mut output = ExecOutput {
        stdout: Vec::new(),
        stderr: Vec::new(),
        code: 0,
    };
    while let Some(event) = run.next().await? {
        match event {
            ExecEvent::Stdout(chunk) => output.stdout.extend_from_slice(&chunk),
            ExecEvent::Stderr(chunk) => output.stderr.extend_from_slice(&chunk),
            ExecEvent::Exited(code) => output.code = code,
        }
    }
    Ok(output)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyEvent {
    Output(Bytes),
    /// The job ended, with its exit code when the guest reported one.
    Exited(Option<i32>),
}

/// One viewer of a terminal job. The job keeps running after [`PtyAttachment::detach`].
#[async_trait]
pub trait PtyAttachment: Send + Sync {
    async fn write(&self, input: &[u8]) -> Result<(), BackendError>;
    async fn resize(&self, size: &PtySize) -> Result<(), BackendError>;
    /// The next output, then `Exited` once the job ends, then `None`.
    async fn recv(&self) -> Result<Option<PtyEvent>, BackendError>;
    async fn detach(&self) -> Result<(), BackendError>;
}

pub struct PtyJob {
    pub id: String,
    pub attachment: Box<dyn PtyAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSummary {
    pub id: String,
    pub command: Vec<String>,
    pub tty: bool,
    pub running: bool,
}

/// Which bytes of a guest file a read takes: at most `length` from `offset`, of a regular file
/// no larger than `max_size` when one is set. A ranged read touches only the bytes it takes, so a
/// page of a file of any size costs its own length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRead {
    pub offset: u64,
    pub length: usize,
    pub max_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSlice {
    pub bytes: Bytes,
    /// The whole file's size.
    pub size: u64,
}

impl FileRead {
    /// Refuses a file of `size` bytes past [`FileRead::max_size`].
    pub fn check(&self, path: &str, size: u64) -> Result<(), BackendError> {
        match self.max_size {
            Some(max) if size > max => Err(BackendError::TooLarge {
                path: path.to_owned(),
                size,
                max,
            }),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageInfo {
    pub digest: Option<String>,
    pub labels: BTreeMap<String, String>,
    /// The image's entrypoint followed by its CMD.
    pub command: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub group: String,
    pub digest: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Digests {
    pub images: Vec<String>,
}

/// A disk whose blocks [`ComputerBackend::usage`] counts.
#[derive(Debug, Clone, Copy)]
pub enum Usage<'a> {
    /// The disks of the computer the runtime knows by this name, without its home.
    Computer(&'a str),
    Home(&'a str),
    Capture(&'a Capture),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FreshSource {
    Draft { image: String },
    Capture(Capture),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshSpec {
    pub name: String,
    pub source: FreshSource,
    pub size: Size,
    pub home: Option<String>,
    /// Whose private Caudra disks to attach, and how its Caudra reaches the host.
    pub node: Option<(ComputerId, NodeTransport)>,
    pub desktop: Option<PublishedPort>,
    pub max_duration: Option<Duration>,
    pub policy: Policy,
}

pub fn pinned_image(reference: &str, digest: &str) -> Result<String, BackendError> {
    let parsed = reference
        .parse::<Reference>()
        .map_err(|_| BackendError::Invalid(INVALID_PIN.into()))?;
    if parsed.digest().is_some_and(|pin| pin != digest)
        || !digest.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == SHA256_HEX
                && hex
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        })
    {
        return Err(BackendError::Invalid(INVALID_PIN.into()));
    }
    Ok(Reference::with_digest(
        parsed.registry().into(),
        parsed.repository().into(),
        digest.into(),
    )
    .whole())
}

pub(crate) fn disk_id(id: &str) -> Result<(), BackendError> {
    if id.len() > MAX_DISK_ID
        || !id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(BackendError::Invalid(
            "invalid private disk or capture ID".into(),
        ));
    }
    Ok(())
}

impl FreshSpec {
    pub(crate) fn validate(&self) -> Result<u8, BackendError> {
        if self.size.cpus == 0
            || self.size.memory_mib == 0
            || self.size.disk_gib == 0
            || self.size.disk_gib.checked_mul(MIB_PER_GIB).is_none()
        {
            return Err(BackendError::Invalid("invalid computer size".into()));
        }
        if self
            .max_duration
            .is_some_and(|limit| limit.is_zero() || limit.subsec_nanos() != 0)
        {
            return Err(BackendError::Invalid(
                "set the lifetime to a positive number of whole seconds".into(),
            ));
        }
        if self
            .desktop
            .as_ref()
            .is_some_and(|port| port.host == 0 || port.guest == 0)
        {
            return Err(BackendError::Invalid("desktop ports cannot be zero".into()));
        }
        if let Some(home) = &self.home {
            disk_id(home)?;
        }
        if let Some((id, _)) = self.node
            && self
                .home
                .as_ref()
                .is_none_or(|home| *home != id.to_string())
        {
            return Err(BackendError::Invalid(
                "The node must use this computer's private home.".into(),
            ));
        }
        if let FreshSource::Draft { image } = &self.source {
            if self.home.is_none() {
                return Err(BackendError::Invalid(
                    "a draft needs a private home disk".into(),
                ));
            }
            let (_, digest) = image
                .rsplit_once('@')
                .ok_or_else(|| BackendError::Invalid(INVALID_PIN.into()))?;
            pinned_image(image, digest)?;
        }
        guest_cpus(self.size.cpus)
    }
}

pub(crate) fn guest_cpus(cpus: u32) -> Result<u8, BackendError> {
    u8::try_from(cpus)
        .map_err(|_| BackendError::Invalid(format!("a computer has at most {} CPUs", u8::MAX)))
}

fn unsupported() -> BackendError {
    BackendError::Invalid(NO_TEMPLATES.into())
}

#[async_trait]
pub trait ComputerBackend: Send + Sync {
    /// The name Caudra records as each computer's backend.
    fn kind(&self) -> &'static str;
    fn supports_templates(&self) -> bool {
        false
    }
    async fn capture(&self, _name: &str, _group: &str) -> Result<Capture, BackendError> {
        Err(unsupported())
    }
    async fn recover_capture(
        &self,
        _name: &str,
        _group: &str,
    ) -> Result<Option<Capture>, BackendError> {
        Err(unsupported())
    }
    async fn validate_capture(&self, _capture: &Capture) -> Result<(), BackendError> {
        Err(unsupported())
    }
    async fn remove_capture(&self, _capture: &Capture) -> Result<(), BackendError> {
        Err(unsupported())
    }
    fn transfer_root(&self) -> Result<PathBuf, BackendError> {
        Err(unsupported())
    }
    fn free_bytes(&self) -> Result<u64, BackendError> {
        Err(unsupported())
    }
    async fn digests(&self) -> Result<Digests, BackendError> {
        Err(unsupported())
    }
    async fn save_capture(
        &self,
        _capture: &Capture,
        _path: &Path,
        _images: &[String],
    ) -> Result<(), BackendError> {
        Err(unsupported())
    }
    async fn load_capture(
        &self,
        _capture: &Capture,
        _path: &Path,
        _limit: u64,
    ) -> Result<(), BackendError> {
        Err(unsupported())
    }
    /// Only for a locally allocated staging group, including an interrupted SDK import.
    async fn discard_staged_capture(&self, _group: &str) -> Result<(), BackendError> {
        Err(unsupported())
    }
    /// The bytes the disk's blocks take on this machine, which for a sparse disk is far less
    /// than its capacity. Zero for a computer the runtime no longer has.
    async fn usage(&self, _disk: Usage<'_>) -> Result<u64, BackendError> {
        Err(unsupported())
    }
    async fn save_home(&self, _id: &str, _path: &Path) -> Result<(), BackendError> {
        Err(unsupported())
    }
    /// Installs a home disk `save_home` wrote, refusing one larger than `limit` bytes.
    async fn load_home(&self, _id: &str, _path: &Path, _limit: u64) -> Result<(), BackendError> {
        Err(unsupported())
    }
    async fn create_home(&self, _id: &str, _disk_gib: u32) -> Result<(), BackendError> {
        Err(unsupported())
    }
    async fn copy_home(&self, _source: &str, _target: &str) -> Result<(), BackendError> {
        Err(unsupported())
    }
    async fn verify_home(&self, _name: &str, _home: &str) -> Result<(), BackendError> {
        Err(unsupported())
    }
    async fn verify_boot_home(&self, name: &str, id: ComputerId) -> Result<(), BackendError> {
        self.verify_home(name, &id.to_string()).await
    }
    async fn prepare_node_disks(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        enabled: bool,
    ) -> Result<(), BackendError>;
    async fn remove_node_disks(&self, id: ComputerId) -> Result<(), BackendError>;
    async fn verify_node_disks(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
    ) -> Result<(), BackendError>;
    async fn start_node(
        &self,
        _name: &str,
        _launch: NodeLaunch,
    ) -> Result<NodeProcess, BackendError> {
        Err(unsupported())
    }
    /// The digests of the cached archives that hold the build a computer's Caudra needs, newest
    /// first.
    async fn node_builds(&self) -> Result<Vec<[u8; 32]>, BackendError> {
        Ok(Vec::new())
    }
    async fn reconcile_local_node(
        &self,
        name: &str,
        id: ComputerId,
        private_home: bool,
        user: &str,
        digest: [u8; 32],
    ) -> Result<(), BackendError>;
    async fn remove_home(&self, _id: &str) -> Result<(), BackendError> {
        Err(unsupported())
    }
    async fn launch(&self, _spec: &FreshSpec) -> Result<ComputerInfo, BackendError> {
        Err(unsupported())
    }
    async fn initial_home(
        &self,
        _name: &str,
        _user: &str,
        _request: Vec<u8>,
    ) -> Result<Bytes, BackendError> {
        Err(unsupported())
    }
    fn supports_firewall(&self) -> bool {
        false
    }
    async fn replace_policy(
        &self,
        _name: &str,
        _policy: &Policy,
        _desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        Err(BackendError::Invalid(NO_FIREWALL.into()))
    }
    async fn verify_policy(
        &self,
        _name: &str,
        _policy: &Policy,
        _desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        Err(BackendError::Invalid(NO_FIREWALL.into()))
    }
    /// The file every process running computers on this backend locks from checking
    /// `max_running` until the computer it starts runs. `None` when only this process runs them.
    fn capacity_lock(&self) -> Option<&Path> {
        None
    }
    /// The machine the computers run on, `None` when it cannot be read.
    fn machine(&self) -> Option<Machine> {
        machine::machine()
    }
    /// Creates the computer, pulling its image when needed, and boots it, telling `report` how
    /// that goes. Once `cancel` gives up, stops the create, waits until nothing of it runs any
    /// more, and answers [`BackendError::Cancelled`], whatever of the computer it made by then.
    async fn create(
        &self,
        spec: &CreateSpec,
        report: Report<'_>,
        cancel: &Cancel,
    ) -> Result<ComputerInfo, BackendError>;
    /// Boots a stopped computer. The registry calls it only after reading that the computer is
    /// down.
    async fn start(&self, name: &str) -> Result<(), BackendError>;
    /// Shuts a computer down, keeping its disk; a stopped one stays as it is.
    async fn stop(&self, name: &str) -> Result<(), BackendError>;
    /// Publishes a stopped computer's `port` on host port `to` instead, from its next start.
    async fn move_port(&self, name: &str, port: PublishedPort, to: u16)
    -> Result<(), BackendError>;
    /// The size computer `name` takes at its next start.
    async fn size(&self, name: &str) -> Result<Size, BackendError>;
    /// When each field of `resize` would take effect if changed while the computer runs,
    /// without changing anything. A stopped computer takes every field at its next start.
    async fn plan_resize(&self, name: &str, resize: &Resize) -> Result<ResizePlan, BackendError>;
    /// Changes a running computer's size while it runs, refused unless every field can.
    async fn resize_live(&self, name: &str, resize: &Resize) -> Result<(), BackendError>;
    /// Saves a size computer `name` takes at its next start. A disk grows at once when the
    /// computer is stopped.
    async fn save_size(&self, name: &str, resize: &Resize) -> Result<(), BackendError>;
    /// Deletes a stopped computer and its disk.
    async fn remove(&self, name: &str) -> Result<(), BackendError>;
    async fn info(&self, name: &str) -> Result<ComputerInfo, BackendError>;
    async fn list(&self) -> Result<Vec<ComputerInfo>, BackendError>;
    async fn exec(&self, name: &str, spec: &ExecSpec) -> Result<Box<dyn ExecRun>, BackendError>;
    /// Starts a terminal job that outlives this attachment.
    async fn start_pty(&self, name: &str, spec: &PtySpec) -> Result<PtyJob, BackendError>;
    /// Attaches to a terminal job, first replaying up to `replay_bytes` of its recent output.
    async fn attach_pty(
        &self,
        name: &str,
        job: &str,
        replay_bytes: usize,
    ) -> Result<Box<dyn PtyAttachment>, BackendError>;
    /// The jobs still running.
    async fn jobs(&self, name: &str) -> Result<Vec<JobSummary>, BackendError>;
    /// Reads part of a regular file as guest user `user`, root when `None`, refusing any other
    /// kind of file and one past the read's `max_size` before reading it.
    async fn read_file(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
        user: Option<&str>,
    ) -> Result<FileSlice, BackendError>;
    /// Creates or replaces a file as guest user `user`, root when `None`.
    async fn write_file(
        &self,
        name: &str,
        path: &str,
        contents: &[u8],
        user: Option<&str>,
    ) -> Result<(), BackendError>;
    async fn copy_from_host(
        &self,
        name: &str,
        host: &Path,
        guest: &str,
    ) -> Result<(), BackendError>;
    async fn copy_to_host(&self, name: &str, guest: &str, host: &Path) -> Result<(), BackendError>;
    /// The digest and labels of an image already on this machine.
    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo, BackendError>;
    /// Loads a `docker save` or OCI layout archive, naming its first image by `tags` as well, and
    /// returns the references it now has, telling `report` how that goes.
    async fn load_image(
        &self,
        archive: &Path,
        tags: &[String],
        report: Report<'_>,
    ) -> Result<Vec<String>, BackendError>;
    /// The last `max_bytes` of output the computer's commands wrote.
    async fn logs(&self, name: &str, max_bytes: usize) -> Result<LogTail, BackendError>;
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use test_case::test_case;

    use super::{LogTail, Size, pinned_image};

    const ASCII: &[u8] = b"abc";
    /// Three bytes, as `é` takes two.
    const ACCENTED: &[u8] = "xé".as_bytes();
    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test_case("ubuntu:24.04", "docker.io/library/ubuntu"; "normalized")]
    #[test_case("localhost:5000/base:v1", "localhost:5000/base"; "registry_port")]
    fn draft_pin_keeps_the_repository_not_the_tag(image: &str, repository: &str) {
        let pinned = pinned_image(image, DIGEST).unwrap();
        assert_eq!(pinned, format!("{repository}@{DIGEST}"));
        assert_eq!(pinned_image(&pinned, DIGEST).unwrap(), pinned);
        assert!(pinned_image(&pinned, &DIGEST.replace('f', "b")).is_err());
        assert!(pinned_image(image, "sha256:deadbeef").is_err());
    }

    #[test_case(Size { cpus: 1, memory_mib: 2048, disk_gib: 16 }, "1 CPU, 2 GiB memory, 16 GiB disk"; "whole_gib")]
    #[test_case(Size { cpus: 4, memory_mib: 1536, disk_gib: 64 }, "4 CPUs, 1536 MiB memory, 64 GiB disk"; "memory_in_mib")]
    fn a_size_reads_in_the_units_it_was_given(size: Size, expected: &str) {
        assert_eq!(size.to_string(), expected);
    }

    #[test_case(&[ASCII, ACCENTED], 10, false, "abcxé", false; "within_the_budget")]
    #[test_case(&[ASCII, ACCENTED], 3, false, "xé", true; "older_chunks_cut")]
    #[test_case(&[ACCENTED, ASCII], 4, false, "abc", true; "a_character_cut_in_two")]
    #[test_case(&[ASCII], 10, true, "abc", true; "older_entries_left_out")]
    fn a_log_tail_keeps_the_newest_whole_characters(
        chunks: &[&[u8]],
        max_bytes: usize,
        older: bool,
        expected: &str,
        truncated: bool,
    ) {
        let chunks: Vec<Bytes> = chunks
            .iter()
            .map(|chunk| Bytes::from(chunk.to_vec()))
            .collect();

        let tail = LogTail::of(&chunks, max_bytes, older);

        assert_eq!(String::from_utf8(tail.bytes).unwrap(), expected);
        assert_eq!(tail.truncated, truncated);
    }
}
