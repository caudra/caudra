//! What Caudra needs from whatever runs its computers: their lifecycle, commands with streamed
//! output, terminals that outlive their viewers, files, and images.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use caudra_config::computers::ComputerNetwork;
use serde::{Deserialize, Serialize};
use thiserror::Error;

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
    #[error("the computer runtime failed: {0}")]
    Runtime(String),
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
            Self::TimedOut(_) => "timed_out",
            Self::SpawnFailed(_) => "spawn_failed",
            Self::Invalid(_) => "invalid",
            Self::NotAFile(_) => "not_a_file",
            Self::TooLarge { .. } => "too_large",
            Self::AddressInUse => "address_in_use",
            Self::Runtime(_) => "runtime",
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
    pub network: ComputerNetwork,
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

#[async_trait]
pub trait ComputerBackend: Send + Sync {
    /// The name Caudra records as each computer's backend.
    fn kind(&self) -> &'static str;
    /// The file every process running computers on this backend locks from checking
    /// `max_running` until the computer it starts runs. `None` when only this process runs them.
    fn capacity_lock(&self) -> Option<&Path> {
        None
    }
    /// Creates the computer, pulling its image when needed, and boots it.
    async fn create(&self, spec: &CreateSpec) -> Result<ComputerInfo, BackendError>;
    /// Boots a stopped computer. The registry calls it only after reading that the computer is
    /// down.
    async fn start(&self, name: &str) -> Result<(), BackendError>;
    /// Shuts a computer down, keeping its disk; a stopped one stays as it is.
    async fn stop(&self, name: &str) -> Result<(), BackendError>;
    /// Publishes a stopped computer's `port` on host port `to` instead, from its next start.
    async fn move_port(&self, name: &str, port: PublishedPort, to: u16)
    -> Result<(), BackendError>;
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
    /// Reads part of a regular file, refusing any other kind of file and one past the read's
    /// `max_size` before reading it.
    async fn read_file(
        &self,
        name: &str,
        path: &str,
        read: FileRead,
    ) -> Result<FileSlice, BackendError>;
    async fn write_file(&self, name: &str, path: &str, contents: &[u8])
    -> Result<(), BackendError>;
    async fn copy_from_host(
        &self,
        name: &str,
        host: &Path,
        guest: &str,
    ) -> Result<(), BackendError>;
    async fn copy_to_host(&self, name: &str, guest: &str, host: &Path) -> Result<(), BackendError>;
    /// The digest and labels of an image already on this machine.
    async fn inspect_image(&self, reference: &str) -> Result<ImageInfo, BackendError>;
    /// Loads a `docker save` or OCI layout archive and returns the references it held.
    async fn load_image(&self, archive: &Path) -> Result<Vec<String>, BackendError>;
    /// The last `max_bytes` of output the computer's commands wrote.
    async fn logs(&self, name: &str, max_bytes: usize) -> Result<LogTail, BackendError>;
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use test_case::test_case;

    use super::LogTail;

    const ASCII: &[u8] = b"abc";
    /// Three bytes, as `é` takes two.
    const ACCENTED: &[u8] = "xé".as_bytes();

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
