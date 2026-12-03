//! The git engine: every read that loads a repository's objects runs in a short-lived child
//! process, `caudra __git-engine`, under the time limit and memory cap of its job's [`Class`]. An
//! object whose rebuild takes without bound ends that process, and the process that asked refuses
//! the read with the limit it passed.
//!
//! The engine opens the repository by the git directory the asking process found, never by
//! discovery, loads its object stores once, and refuses a repository whose worktree or object
//! stores differ from those the asking process checked.

#[cfg(debug_assertions)]
use std::env;
#[cfg(all(debug_assertions, target_os = "linux"))]
use std::fs;
#[cfg(debug_assertions)]
use std::hint;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
#[cfg(debug_assertions)]
use std::sync::OnceLock;
use std::time::Duration;

use caudra_engine::frame::{Layout, MAGIC_START};
use caudra_engine::{
    self as engine, EngineError, EngineProcess, MEBIBYTE, Slot, Slots, Spec, process,
};
use gix::ObjectId;
use serde::{Deserialize, Serialize};

pub use caudra_engine::Limits;

use super::repo::{
    FileLog, Repo, RevisionReader, ScmError, bounded_blob, file_log_in, object_sources_of,
    read_error,
};
use crate::fs::confined::{MAX_FILE_BYTES, MAX_GRAPH_BYTES};

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__git-engine";
/// The engines this process runs at once, for every caller together.
pub const MAX_ENGINES: usize = 4;
/// The places among [`MAX_ENGINES`] only [`Class::Interactive`] jobs take, so a reader never
/// waits behind walks and merges alone.
const RESERVED_FOR_INTERACTIVE: usize = 1;
pub const INTERACTIVE_LIMITS: Limits = Limits {
    time: Duration::from_secs(30),
    memory: 1024 * MEBIBYTE,
};
pub const WALK_LIMITS: Limits = INTERACTIVE_LIMITS;
pub const MERGE_LIMITS: Limits = Limits {
    time: Duration::from_secs(60),
    memory: 2048 * MEBIBYTE,
};
/// How long an interactive job waits for a place before it is refused as busy.
const INTERACTIVE_WAIT: Duration = Duration::from_secs(10);
/// The stack a job runs on. It counts toward the memory cap.
const STACK_BYTES: usize = 16 * 1024 * 1024;
const MAGIC: [u8; 4] = [MAGIC_START, b'G', b'I', b'T'];
/// The largest JSON head a frame carries: a status of 10,000 entries, or a page of commits.
const MAX_HEAD_BYTES: usize = 16 * 1024 * 1024;
/// The most files one frame carries: a path's two sides.
const MAX_FILES: u8 = 2;
/// The most bytes one file a frame carries may hold: the larger of a file's limit and a graph's.
const MAX_PART_BYTES: u64 = if MAX_GRAPH_BYTES > MAX_FILE_BYTES {
    MAX_GRAPH_BYTES
} else {
    MAX_FILE_BYTES
};
/// Where the engine runs, so no relative path it meets resolves against the asking process's
/// folder.
const WORKING_DIRECTORY: &str = "/";
/// What the engine keeps of this process's environment: where git finds the user's global
/// configuration, excludes and attributes. Every other `GIT_*` variable stays out.
#[cfg(not(windows))]
const KEPT_VARIABLES: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
];
#[cfg(windows)]
const KEPT_VARIABLES: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "USERPROFILE",
    "APPDATA",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
];
const ENGINE_NAME: &str = "the git engine";
const JOB_THREAD: &str = "git-engine";
const PANICKED: &str = "the git engine failed on this repository";
const MISMATCHED: &str = "the git engine answered another job than the one asked";
pub const REPOSITORY_CHANGED: &str =
    "the repository reads its objects from other places than when it was checked";
#[cfg(all(debug_assertions, target_os = "linux"))]
const OWN_DESCRIPTORS: &str = "/proc/self/fd";

static SLOTS: Slots = Slots::reserving(MAX_ENGINES, RESERVED_FOR_INTERACTIVE);
#[cfg(debug_assertions)]
static STARTED_FROM: OnceLock<(PathBuf, Limits)> = OnceLock::new();

/// Has [`Engine::current`] run every job of this process in the engine of the `caudra` binary at
/// `binary`, held to `limits`, for tests that reach the engine through its callers. The first
/// call holds. Debug builds only.
#[cfg(debug_assertions)]
pub fn start_from(binary: PathBuf, limits: Limits) {
    STARTED_FROM.get_or_init(|| (binary, limits));
}

/// What a job costs at most, which sets its limits and the places it may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Class {
    /// A read a person waits on: a status, a file's sides, a commit's files.
    Interactive,
    /// A walk through history: a graph, an overview, a comparison of branches.
    Walk,
    /// A merge computed to tell whether it conflicts, or to preview it.
    Merge,
}

impl Class {
    pub const fn limits(self) -> Limits {
        match self {
            Self::Interactive => INTERACTIVE_LIMITS,
            Self::Walk => WALK_LIMITS,
            Self::Merge => MERGE_LIMITS,
        }
    }

    /// A place for a job of this class held to `limits`: any place for an interactive job within
    /// [`INTERACTIVE_WAIT`], else one past those reserved within the job's time limit.
    fn place(self, limits: &Limits, stop: &dyn Fn() -> bool) -> Result<Slot<'static>, EngineError> {
        match self {
            Self::Interactive => SLOTS.take(INTERACTIVE_WAIT, stop),
            Self::Walk | Self::Merge => SLOTS.take_unreserved(limits.time, stop),
        }
    }
}

/// A repository as the asking process approved it: the git directory the engine opens, its
/// worktree, and every place it may read objects from, each canonical.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checked {
    git_dir: PathBuf,
    workdir: Option<PathBuf>,
    sources: Vec<PathBuf>,
}

impl Checked {
    pub fn workdir(&self) -> Option<&Path> {
        self.workdir.as_deref()
    }

    /// Every place the repository reads objects from: the git directory every worktree shares,
    /// its own object directory, then every alternate object directory it borrows from.
    pub fn object_sources(&self) -> &[PathBuf] {
        &self.sources
    }

    /// The repository with a worktree that holds `folder`, as it stands now.
    fn holding(folder: &Path) -> Result<Self, ScmError> {
        let repo = workcell_git::discover(folder).map_err(read_error)?;
        let workdir = repo
            .workdir()
            .ok_or_else(|| ScmError::NotARepository(folder.to_path_buf()))?;
        Ok(Self {
            git_dir: repo.git_dir().to_path_buf(),
            workdir: Some(canonical(workdir)?),
            sources: object_sources_of(&repo)?,
        })
    }

    /// `repo` as approved to read objects from `approved` and nowhere else. Reads none of the
    /// repository's files, so no file there can stall or swell the asking process.
    fn of(repo: &Repo, approved: &[PathBuf]) -> Result<Self, ScmError> {
        Ok(Self {
            git_dir: repo.git_dir().to_path_buf(),
            workdir: Some(canonical(repo.workdir())?),
            sources: approved.to_vec(),
        })
    }

    /// The repository, its object stores loaded once and never looked up again, while its
    /// worktree and object stores are those checked.
    fn open(&self) -> Result<gix::Repository, ScmError> {
        let mut repo = workcell_git::open(&self.git_dir).map_err(read_error)?;
        repo.objects.refresh_never();
        let workdir = repo.workdir().map(canonical).transpose()?;
        match workdir == self.workdir && object_sources_of(&repo)? == self.sources {
            true => Ok(repo),
            false => Err(ScmError::Read(REPOSITORY_CHANGED.to_owned())),
        }
    }
}

fn canonical(path: &Path) -> Result<PathBuf, ScmError> {
    path.canonicalize().map_err(read_error)
}

/// The git engine as [`caudra_engine`] runs it.
struct Git;

impl EngineProcess for Git {
    type Job = Job;
    type Answer = Answer;
    type Error = ScmError;

    const SPEC: Spec = Spec {
        command: ENGINE_COMMAND,
        name: ENGINE_NAME,
        thread: JOB_THREAD,
        limits: MERGE_LIMITS,
        stack_bytes: STACK_BYTES,
        environment: KEPT_VARIABLES,
        slots: &SLOTS,
        frame: Layout {
            magic: MAGIC,
            max_head_bytes: MAX_HEAD_BYTES,
            max_frame_bytes: MAX_HEAD_BYTES + MAX_FILES as usize * MAX_PART_BYTES as usize,
            max_parts: MAX_FILES,
        },
        panicked: PANICKED,
    };

    fn limits(job: &Job) -> Limits {
        job.class().limits()
    }

    fn answer(job: Job, _: Vec<Vec<u8>>) -> engine::Response<Self> {
        answer(job)
    }
}

impl From<EngineError> for ScmError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TimeLimit(seconds) => Self::TimeLimit(seconds),
            EngineError::MemoryLimit(mebibytes) => Self::MemoryLimit(mebibytes),
            EngineError::Busy => Self::Busy,
            EngineError::Cancelled => Self::Cancelled,
            EngineError::Restart => Self::Restart,
            error @ (EngineError::TooLarge { .. }
            | EngineError::StackOverflow
            | EngineError::Failed(_)) => Self::Read(error.to_string()),
        }
    }
}

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    engine::run_if_asked::<Git>()
}

/// Where jobs run.
#[derive(Clone, Debug)]
pub enum Engine {
    /// A process of this binary's [`ENGINE_COMMAND`], held to its job's class's limits, once a
    /// place among the engines this process runs at once is free.
    Own,
    /// This process, for tests. Debug builds only.
    #[cfg(debug_assertions)]
    InProcess,
    /// A process of the [`ENGINE_COMMAND`] of the `caudra` binary at the path given, held to the
    /// limits given, for tests of the binary. It reads objects without gix's allocation limit, as
    /// gix 0.92 reads them, so only the engine's own limits bound it. Debug builds only.
    #[cfg(debug_assertions)]
    Binary(PathBuf, Limits),
    /// [`Self::Binary`] with its memory capped as on macOS, by the arena mimalloc reserves as the
    /// engine starts, in place of Linux's data limit. Debug builds on Linux only.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    Arena(PathBuf, Limits),
}

/// What the engine does.
#[derive(Debug, Serialize, Deserialize)]
enum Job {
    /// Nothing: what starting an engine costs.
    Noop,
    /// Names every place the repository at `git_dir` reads objects from, each canonical.
    Sources { git_dir: PathBuf },
    /// Finds the repository whose worktree holds `folder`.
    Locate { folder: PathBuf },
    /// Reads the blob `id`, refused past [`MAX_FILE_BYTES`]. Gives its bytes.
    Blob { repository: Checked, id: String },
    /// Reads the file at `relative` in the commit `revision` names exactly. Gives its bytes, or
    /// nothing when that commit has no such file.
    RevisionBytes {
        repository: Checked,
        revision: String,
        relative: String,
    },
    /// Lists the page from `offset` of at most `limit` commits `HEAD` reaches that wrote the file
    /// at `relative` new bytes.
    FileLog {
        repository: Checked,
        relative: String,
        offset: usize,
        limit: usize,
    },
    /// Computes as a job of the class given until a limit ends it.
    #[cfg(debug_assertions)]
    Spin(Class),
    /// Tells the limits the engine holds itself to.
    #[cfg(debug_assertions)]
    Confined,
    /// Names the variables of the engine's environment.
    #[cfg(debug_assertions)]
    Environment,
    /// Names the engine's open file descriptors.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    Descriptors,
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    Done,
    Sources(Vec<PathBuf>),
    Located(Checked),
    /// Gives the blob's bytes.
    Blob,
    /// Gives the file's bytes, or nothing when the commit has no such file.
    Revision,
    FileLog(FileLog),
    #[cfg(debug_assertions)]
    Names(Vec<String>),
    #[cfg(debug_assertions)]
    Confined(Option<Limits>),
}

impl Job {
    fn class(&self) -> Class {
        match self {
            Self::Noop
            | Self::Sources { .. }
            | Self::Locate { .. }
            | Self::Blob { .. }
            | Self::RevisionBytes { .. } => Class::Interactive,
            Self::FileLog { .. } => Class::Walk,
            #[cfg(debug_assertions)]
            Self::Spin(class) => *class,
            #[cfg(debug_assertions)]
            Self::Confined | Self::Environment => Class::Interactive,
            #[cfg(all(debug_assertions, target_os = "linux"))]
            Self::Descriptors => Class::Interactive,
        }
    }
}

type Response = Result<(Answer, Vec<Vec<u8>>), ScmError>;

impl Engine {
    /// Where this process runs jobs: in the engine's process, or where a test said, through
    /// [`start_from`] or in itself.
    pub fn current() -> Self {
        #[cfg(debug_assertions)]
        {
            if let Some((binary, limits)) = STARTED_FROM.get() {
                return Self::Binary(binary.clone(), limits.clone());
            }
            if cfg!(test) || engine::in_process() {
                return Self::InProcess;
            }
        }
        Self::Own
    }

    /// Starts an engine that does nothing, as a measure of what one costs.
    pub fn noop(&self) -> Result<(), ScmError> {
        match self.run(Job::Noop, &never)? {
            (Answer::Done, files) if files.is_empty() => Ok(()),
            _ => Err(mismatched()),
        }
    }

    /// Every place `repo` reads objects from, each canonical: the git directory every worktree
    /// shares, its own object directory, then every alternate object directory it borrows from,
    /// read by the engine, so the files that name them never reach this process. Refused once
    /// `stop` answers true.
    pub fn object_sources(
        &self,
        repo: &Repo,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<PathBuf>, ScmError> {
        let job = Job::Sources {
            git_dir: repo.git_dir().to_path_buf(),
        };
        match self.run(job, stop)? {
            (Answer::Sources(sources), _) => Ok(sources),
            _ => Err(mismatched()),
        }
    }

    /// The bytes of the blob `id` names exactly in `repo`, read only while `repo` reads its
    /// objects from the `approved` places, those [`Self::object_sources`] named when the caller
    /// approved them, and refused past [`MAX_FILE_BYTES`] or once `stop` answers true.
    pub fn blob(
        &self,
        repo: &Repo,
        approved: &[PathBuf],
        id: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, ScmError> {
        let job = Job::Blob {
            repository: Checked::of(repo, approved)?,
            id: id.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Blob, files) => files.into_iter().next().ok_or_else(mismatched),
            _ => Err(mismatched()),
        }
    }

    /// The repository whose worktree holds `folder`, found by the engine, so none of its files
    /// reach this process. Refused once `stop` answers true.
    pub fn locate(&self, folder: &Path, stop: &dyn Fn() -> bool) -> Result<Checked, ScmError> {
        let job = Job::Locate {
            folder: folder.to_path_buf(),
        };
        match self.run(job, stop)? {
            (Answer::Located(repository), _) => Ok(repository),
            _ => Err(mismatched()),
        }
    }

    /// The bytes of the file at `relative` in the commit `revision` names exactly in
    /// `repository`, which [`Self::locate`] found when the caller approved its object stores,
    /// `None` when that commit has no such file. Read only while the repository's worktree and
    /// object stores are still those, and refused past [`MAX_GRAPH_BYTES`] for a `.cgraph` graph
    /// and [`MAX_FILE_BYTES`] for any other file, or once `stop` answers true.
    pub fn revision_bytes(
        &self,
        repository: &Checked,
        revision: &str,
        relative: &str,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<u8>>, ScmError> {
        let job = Job::RevisionBytes {
            repository: repository.clone(),
            revision: revision.to_owned(),
            relative: relative.to_owned(),
        };
        match self.run(job, stop)? {
            (Answer::Revision, files) if files.len() <= 1 => Ok(files.into_iter().next()),
            _ => Err(mismatched()),
        }
    }

    /// One page, from `offset` and at most `limit` long, of the commits `HEAD` reaches in
    /// `repository` that wrote the file at `relative` new bytes, newest first, each with the
    /// SHA-256 of what it wrote. Walked only while the repository's worktree and object stores
    /// are those [`Self::locate`] found, and refused once `stop` answers true.
    pub fn file_log(
        &self,
        repository: &Checked,
        relative: &str,
        offset: usize,
        limit: usize,
        stop: &dyn Fn() -> bool,
    ) -> Result<FileLog, ScmError> {
        let job = Job::FileLog {
            repository: repository.clone(),
            relative: relative.to_owned(),
            offset,
            limit,
        };
        match self.run(job, stop)? {
            (Answer::FileLog(log), files) if files.is_empty() => Ok(log),
            _ => Err(mismatched()),
        }
    }

    /// Computes in a job of `class` until a limit ends it or `stop` answers true. Debug builds
    /// only.
    #[cfg(debug_assertions)]
    pub fn spin(&self, class: Class, stop: &dyn Fn() -> bool) -> Result<(), ScmError> {
        self.run(Job::Spin(class), stop).map(|_| ())
    }

    /// The limits the engine of [`Self::Binary`] holds its job to when the request asks for
    /// `asked`, sent as asked, through none of the places. Debug builds only.
    #[cfg(debug_assertions)]
    pub fn confined(&self, asked: &Limits) -> Result<Option<Limits>, ScmError> {
        let Self::Binary(binary, _) = self else {
            return Err(mismatched());
        };
        let command = at_root(process::engine_command::<Git>(binary));
        match process::run::<Git>(command, asked, Job::Confined, &[], &never)? {
            (Answer::Confined(limits), _) => Ok(limits),
            _ => Err(mismatched()),
        }
    }

    /// The names of the variables the engine's process starts with. Debug builds only.
    #[cfg(debug_assertions)]
    pub fn environment(&self) -> Result<Vec<String>, ScmError> {
        self.names(Job::Environment)
    }

    /// The file descriptors the engine's process holds open, by number. Debug builds on Linux
    /// only.
    #[cfg(all(debug_assertions, target_os = "linux"))]
    pub fn descriptors(&self) -> Result<Vec<String>, ScmError> {
        self.names(Job::Descriptors)
    }

    #[cfg(debug_assertions)]
    fn names(&self, job: Job) -> Result<Vec<String>, ScmError> {
        match self.run(job, &never)? {
            (Answer::Names(names), _) => Ok(names),
            _ => Err(mismatched()),
        }
    }

    /// Runs `job` once a place for its class is free, ending a child process that runs it once
    /// `stop` answers true.
    fn run(&self, job: Job, stop: &dyn Fn() -> bool) -> Response {
        let class = job.class();
        let (command, limits) = match self {
            Self::Own => (process::own_command::<Git>()?, class.limits()),
            #[cfg(debug_assertions)]
            Self::InProcess => return answer(job),
            #[cfg(debug_assertions)]
            Self::Binary(binary, limits) => (
                unbounded(process::engine_command::<Git>(binary)),
                limits.clone(),
            ),
            #[cfg(all(debug_assertions, target_os = "linux"))]
            Self::Arena(binary, limits) => (
                unbounded(process::arena_command::<Git>(binary, limits)),
                limits.clone(),
            ),
        };
        let _slot = class.place(&limits, stop)?;
        process::held_with::<Git>(at_root(command), &limits, job, &[], stop)
    }
}

fn at_root(mut command: Command) -> Command {
    command.current_dir(WORKING_DIRECTORY);
    command
}

/// `command` with gix's allocation limit lifted in the engine it starts.
#[cfg(debug_assertions)]
fn unbounded(mut command: Command) -> Command {
    command.env(workcell_git::UNBOUNDED_VARIABLE, "1");
    command
}

fn never() -> bool {
    false
}

fn mismatched() -> ScmError {
    ScmError::Read(MISMATCHED.to_owned())
}

/// Runs `job`: what the engine's process does with a request.
fn answer(job: Job) -> Response {
    match job {
        Job::Noop => Ok((Answer::Done, Vec::new())),
        Job::Sources { git_dir } => {
            let repo = workcell_git::open(git_dir).map_err(read_error)?;
            Ok((Answer::Sources(object_sources_of(&repo)?), Vec::new()))
        }
        Job::Locate { folder } => Ok((Answer::Located(Checked::holding(&folder)?), Vec::new())),
        Job::Blob { repository, id } => {
            let repo = repository.open()?;
            let id =
                ObjectId::from_hex(id.as_bytes()).map_err(|_| ScmError::InvalidRevision(id))?;
            Ok((Answer::Blob, vec![bounded_blob(&repo, id)?]))
        }
        Job::RevisionBytes {
            repository,
            revision,
            relative,
        } => {
            let bytes = RevisionReader::new(repository.open()?).bytes(&revision, &relative)?;
            Ok((Answer::Revision, bytes.into_iter().collect()))
        }
        Job::FileLog {
            repository,
            relative,
            offset,
            limit,
        } => {
            let log = file_log_in(&repository.open()?, &relative, offset, limit)?;
            Ok((Answer::FileLog(log), Vec::new()))
        }
        #[cfg(debug_assertions)]
        Job::Spin(_) => loop {
            hint::spin_loop();
        },
        #[cfg(debug_assertions)]
        Job::Confined => Ok((
            Answer::Confined(process::confined_to().cloned()),
            Vec::new(),
        )),
        #[cfg(debug_assertions)]
        Job::Environment => Ok((
            Answer::Names(
                env::vars_os()
                    .map(|(name, _)| name.to_string_lossy().into_owned())
                    .collect(),
            ),
            Vec::new(),
        )),
        #[cfg(all(debug_assertions, target_os = "linux"))]
        Job::Descriptors => Ok((Answer::Names(descriptors()?), Vec::new())),
    }
}

/// The numbers of this process's open file descriptors, less the one that lists them.
#[cfg(all(debug_assertions, target_os = "linux"))]
fn descriptors() -> Result<Vec<String>, ScmError> {
    let listing = canonical(Path::new(OWN_DESCRIPTORS))?;
    let mut numbers = Vec::new();
    for entry in fs::read_dir(&listing).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        if fs::read_link(entry.path()).is_ok_and(|target| target == listing) {
            continue;
        }
        numbers.push(entry.file_name().to_string_lossy().into_owned());
    }
    numbers.sort();
    Ok(numbers)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use workcell_git::testing::{Link, write_pack};

    use super::*;

    const TIP: &[u8] = b"tip";
    const SMALL_BASE: u64 = 1024;
    const OBJECTS: &str = "objects";
    const ALTERNATES: &str = "objects/info/alternates";

    fn repository() -> (TempDir, Repo, ObjectId) {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = gix::init(dir.path()).unwrap().git_dir().to_path_buf();
        let tip = write_pack(&git_dir.join(OBJECTS), SMALL_BASE, &[Link::Insert(TIP)]);
        let repo = Repo::discover(dir.path()).unwrap();
        (dir, repo, tip)
    }

    #[test]
    fn a_blob_reads_from_the_repository_checked() {
        let (_dir, repo, tip) = repository();
        let engine = Engine::current();
        let approved = engine.object_sources(&repo, &never).unwrap();
        assert_eq!(
            engine
                .blob(&repo, &approved, &tip.to_string(), &never)
                .unwrap(),
            TIP
        );
    }

    /// A repository that borrows objects from another store since it was checked is refused
    /// before any object is read.
    #[test]
    fn a_repository_reading_objects_from_elsewhere_than_checked_is_refused() {
        let (_dir, repo, _) = repository();
        let approved = Engine::current().object_sources(&repo, &never).unwrap();
        let checked = Checked::of(&repo, &approved).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(
            repo.git_dir().join(ALTERNATES),
            elsewhere.path().as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        assert!(matches!(
            checked.open(),
            Err(ScmError::Read(why)) if why == REPOSITORY_CHANGED
        ));
    }
}
