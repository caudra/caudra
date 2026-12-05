//! Reads a local repository's status, two sides of a diff, a conflict, what a commit or range
//! changed and the commit graph in the git engine, off the UI thread, and writes hunks and
//! conflict resolutions there too.
//! Each kind of read runs one request at a time and keeps one more waiting: asking again stops
//! the request before it, whose engine is killed, and takes the waiting one's place. Only the
//! answer to the newest request lands.

use std::io;
use std::iter;
use std::mem;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Instant;

use caudra_files::fs::backend::WorkbenchPath;
use caudra_files::fs::confined::Root;
use caudra_files::scm::engine::{Checked, Engine, GRAPH_PAGE_LIMIT, SidesOf, StatusRead};
use caudra_files::scm::repo::{
    Commit, CommitFiles, CommitPath, Expected, GraphPage, HistorySource, HunkEdit, HunkError,
    Resolution, ResolveError, Seen,
};
#[cfg(test)]
use smol::channel::{self, Receiver, Sender};
use tracing::{debug, error, warn};

use super::conflict::Resolver;
use super::graph::{History, Range};
use super::hunk::ChangeDiff;
use super::repo::{BlobSides, Change, Repo, ScmError};

const THREAD_NAME: &str = "workbench-git";
const STATUS_READ: &str = "status";
const SIDES_READ: &str = "sides";
const CONFLICT_READ: &str = "conflict";
const FILES_READ: &str = "files";
const GRAPH_READ: &str = "graph";
const WRITE: &str = "write";
/// Commits a local graph reads at a time.
pub(crate) const GRAPH_PAGE: usize = GRAPH_PAGE_LIMIT;
const MILLIS_PER_SECOND: f64 = 1000.0;

/// A status, and what [`Repo::seen`] read of the paths a discard of its unstaged changes covers.
pub(crate) type StatusAnswer = Result<(StatusRead, Vec<Seen>), ScmError>;
pub(crate) type SidesAnswer = (Opening, Result<BlobSides, ScmError>);
pub(crate) type ConflictAnswer = (Conflicting, Result<Option<Resolver>, ResolveError>);
/// The key a commit's or range's paths are opened under, and the paths.
pub(crate) type FilesAnswer = (String, Result<CommitFiles, ScmError>);

/// What two sides are read for, which their answer opens once it lands.
pub(crate) enum Opening {
    /// A change of the status, opened as a diff tab.
    Change(Change),
    /// One path of a commit, opened as a diff tab.
    CommitFile(Commit, CommitPath),
    /// One path of an incoming or outgoing range, opened as a diff tab.
    RangeFile(Range, CommitPath),
    /// The change the diff tab filed at `tab` shows, read again once a hunk moved, its caret put
    /// near hunk `near`.
    Reread {
        tab: WorkbenchPath,
        diff: ChangeDiff,
        near: usize,
    },
}

impl Opening {
    fn sides(&self) -> SidesOf {
        match self {
            Self::Change(change) => SidesOf::Change {
                relative: change.relative.clone(),
                from: change.from.clone(),
                staged: change.staged,
            },
            Self::Reread { diff, .. } => SidesOf::Change {
                relative: diff.relative().to_owned(),
                from: diff.from().map(str::to_owned),
                staged: diff.staged(),
            },
            Self::CommitFile(commit, file) => SidesOf::Commit {
                revision: commit.id.clone(),
                path: file.relative.clone(),
                from: file.from.clone(),
            },
            Self::RangeFile(range, file) => SidesOf::Range {
                base: range.base.clone(),
                head: range.head.clone(),
                path: file.relative.clone(),
                from: file.from.clone(),
            },
        }
    }
}

/// What a conflict is read for, which its answer opens once it lands.
pub(crate) enum Conflicting {
    /// A conflicted change of the status, opened as a merge tab.
    Open(Change),
    /// The conflict at `relative` the merge tab filed at `tab` shows, read again.
    Reread {
        tab: WorkbenchPath,
        relative: String,
    },
}

impl Conflicting {
    fn relative(&self) -> &str {
        match self {
            Self::Open(change) => &change.relative,
            Self::Reread { relative, .. } => relative,
        }
    }
}

/// A write to the repository, read and done in the git engine off the UI thread.
pub(crate) enum Write {
    /// `edit`, made from the diff the tab filed at `shown` shows, read again once it is done with
    /// its caret near hunk `near`.
    Hunk {
        edit: HunkEdit,
        shown: Option<Box<(WorkbenchPath, ChangeDiff)>>,
        near: usize,
    },
    /// `resolution` of the conflict at `relative` the merge tab filed at `tab` shows, staged.
    Resolve {
        tab: WorkbenchPath,
        relative: String,
        resolution: Resolution,
        expected: Expected,
    },
    /// `paths` staged, or unstaged when `unstage` is set.
    Stage { paths: Vec<String>, unstage: bool },
    /// The worktree's copy of each path `seen` names thrown away and restored from the index,
    /// unless the path moved away from what `seen` holds.
    Discard { seen: Vec<Seen> },
}

/// A [`Write`] done, and what came of it.
pub(crate) enum Written {
    Hunk {
        edit: HunkEdit,
        shown: Option<Box<(WorkbenchPath, ChangeDiff)>>,
        near: usize,
        result: Result<(), HunkError>,
    },
    Resolve {
        tab: WorkbenchPath,
        relative: String,
        result: Result<(), ResolveError>,
    },
    Staged(Result<(), ScmError>),
    /// `paths` are where the files were, in the repository the write ran in.
    Discarded {
        paths: Vec<PathBuf>,
        result: Result<(), ScmError>,
    },
}

impl Written {
    /// Whether the write went through.
    pub(crate) fn wrote(&self) -> bool {
        match self {
            Self::Hunk { result, .. } => result.is_ok(),
            Self::Resolve { result, .. } => result.is_ok(),
            Self::Staged(result) | Self::Discarded { result, .. } => result.is_ok(),
        }
    }
}

impl Write {
    /// Does the write in `repo`, or answers `unstarted` when it never ran.
    fn run(self, repo: &Repo, unstarted: Option<&io::Error>) -> Written {
        let root = || Root::new(repo.workdir());
        match self {
            Self::Hunk { edit, shown, near } => {
                let result = match unstarted {
                    Some(error) => Err(unstarted_error(error).into()),
                    None => root()
                        .map_err(HunkError::from)
                        .and_then(|root| repo.apply_hunk(&root, &edit)),
                };
                Written::Hunk {
                    edit,
                    shown,
                    near,
                    result,
                }
            }
            Self::Resolve {
                tab,
                relative,
                resolution,
                expected,
            } => {
                let result = match unstarted {
                    Some(error) => Err(unstarted_error(error).into()),
                    None => root().map_err(ResolveError::from).and_then(|root| {
                        repo.resolve(&root, &relative, &resolution, &expected, true)
                    }),
                };
                Written::Resolve {
                    tab,
                    relative,
                    result,
                }
            }
            Self::Stage { paths, unstage } => Written::Staged(match unstarted {
                Some(error) => Err(unstarted_error(error)),
                None if unstage => repo.unstage_all(&path_strs(&paths)),
                None => paths.iter().try_for_each(|relative| repo.stage(relative)),
            }),
            Self::Discard { seen } => Written::Discarded {
                paths: seen
                    .iter()
                    .map(|seen| repo.workdir().join(seen.relative()))
                    .collect(),
                result: match unstarted {
                    Some(error) => Err(unstarted_error(error)),
                    None => repo.discard(&seen),
                },
            },
        }
    }
}

/// Every path a discard of the unstaged `changes` covers: each one's, and where a rename moved
/// it from.
pub(crate) fn discarded_paths(changes: &[Change]) -> Vec<&str> {
    changes
        .iter()
        .filter(|change| !change.staged)
        .flat_map(|change| iter::once(change.relative.as_str()).chain(change.from.as_deref()))
        .collect()
}

fn path_strs(paths: &[String]) -> Vec<&str> {
    paths.iter().map(String::as_str).collect()
}

/// What a commit or a range changed.
pub(crate) enum FilesOf {
    Commit(String),
    Range(Range),
}

/// What a read of the commit graph answers.
pub(crate) enum GraphAnswer {
    /// The history from its first commit, and the local branches it could walk instead, `None`
    /// when they could not be read.
    Listed(Result<(History, Option<Vec<String>>), ScmError>),
    /// The page from the commit `next`.
    Page {
        next: usize,
        page: Result<GraphPage, ScmError>,
    },
}

type Job = Box<dyn FnOnce() + Send + 'static>;
type ReadFn<T> = Box<dyn FnOnce(Run<'_>) -> T + Send + 'static>;

/// How a read runs: until its stop answers true, or not at all because no thread started for it.
pub(crate) enum Run<'a> {
    Until(&'a dyn Fn() -> bool),
    Unstarted(&'a io::Error),
}

/// A request, and the stop that ends it.
struct Request<T> {
    generation: u64,
    stop: Arc<AtomicBool>,
    read: ReadFn<T>,
}

/// An answer, and the request it answers.
struct Landed<T> {
    generation: u64,
    answer: T,
}

/// What a lane shares with the thread that runs its reads.
struct Shared<T> {
    /// The request waiting for the one that runs, which a newer request replaces.
    queued: Option<Request<T>>,
    /// Whether a thread runs the lane's requests.
    working: bool,
    /// The answer that landed last.
    landed: Option<Landed<T>>,
}

/// One kind of read: the newest request, and where its answer lands.
struct Lane<T> {
    /// What the lane reads, as its log lines name it.
    read: &'static str,
    generation: u64,
    asked: Instant,
    stop: Arc<AtomicBool>,
    pending: bool,
    shared: Arc<Mutex<Shared<T>>>,
}

impl<T: Send + 'static> Lane<T> {
    fn new(read: &'static str) -> Self {
        Self {
            read,
            generation: 0,
            asked: Instant::now(),
            stop: Arc::default(),
            pending: false,
            shared: Arc::new(Mutex::new(Shared {
                queued: None,
                working: false,
                landed: None,
            })),
        }
    }

    /// Stops the request before and has `read` run as the newest, until it is stopped: on the
    /// thread already running the lane's reads once that is done, else on one `runner` starts.
    fn ask(&mut self, runner: &Runner, read: impl FnOnce(Run<'_>) -> T + Send + 'static) {
        self.stop.store(true, Ordering::Relaxed);
        self.generation += 1;
        self.asked = Instant::now();
        self.stop = Arc::default();
        self.pending = true;
        let request = Request {
            generation: self.generation,
            stop: Arc::clone(&self.stop),
            read: Box::new(read),
        };
        let start = {
            let mut shared = lock(&self.shared);
            shared.queued = Some(request);
            !mem::replace(&mut shared.working, true)
        };
        if !start {
            return;
        }
        let shared = Arc::clone(&self.shared);
        if let Err(error) = runner.run(Box::new(move || work(&shared))) {
            error!(read = self.read, %error, "failed to start a source control read");
            unstarted(&self.shared, &error);
        }
    }

    /// The answer to the newest request once it landed. An answer to an older one is dropped.
    fn landed(&mut self) -> Option<T> {
        let landed = lock(&self.shared).landed.take()?;
        if landed.generation != self.generation {
            return None;
        }
        self.pending = false;
        debug!(
            read = self.read,
            generation = self.generation,
            waited_ms = self.asked.elapsed().as_secs_f64() * MILLIS_PER_SECOND,
            "source control read landed"
        );
        Some(landed.answer)
    }

    /// Stops the request that runs and forgets the one waiting and any answer, so nothing asked
    /// before lands.
    fn cancel(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.generation += 1;
        self.pending = false;
        let mut shared = lock(&self.shared);
        shared.queued = None;
        shared.landed = None;
    }
}

impl<T> Drop for Lane<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        lock(&self.shared).queued = None;
    }
}

/// Runs the lane's requests one after another until none waits.
fn work<T>(shared: &Mutex<Shared<T>>) {
    loop {
        let request = {
            let mut shared = lock(shared);
            let request = shared.queued.take();
            shared.working = request.is_some();
            request
        };
        let Some(Request {
            generation,
            stop,
            read,
        }) = request
        else {
            return;
        };
        let answer = read(Run::Until(&|| stop.load(Ordering::Relaxed)));
        lock(shared).landed = Some(Landed { generation, answer });
    }
}

/// Answers the waiting request with `error`, since no thread started to run it.
fn unstarted<T>(shared: &Mutex<Shared<T>>, error: &io::Error) {
    let mut shared = lock(shared);
    shared.working = false;
    if let Some(Request {
        generation, read, ..
    }) = shared.queued.take()
    {
        let answer = read(Run::Unstarted(error));
        shared.landed = Some(Landed { generation, answer });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a read that never started answers.
fn unstarted_error(error: &io::Error) -> ScmError {
    ScmError::Read(error.to_string())
}

/// The merge stages of `relative` in `repo`, read in the engine, and the file on disk a
/// resolution replaces, or `None` once nothing is conflicted there.
fn conflict(
    repo: &Repo,
    relative: &str,
    stop: &dyn Fn() -> bool,
) -> Result<Option<Resolver>, ResolveError> {
    let Some(read) = Engine::current().conflict_sides(&Checked::worktree(repo)?, relative, stop)?
    else {
        return Ok(None);
    };
    let on_disk = repo.working_result(&Root::new(repo.workdir())?, relative)?;
    Ok(Some(Resolver::new(relative.to_owned(), read, on_disk)))
}

/// The first `count` commits of the history `source` names in `repo`, or all of it when it is
/// shorter, read a page at a time, and the local branches.
fn listed(
    repo: &Repo,
    source: &HistorySource,
    count: usize,
    stop: &dyn Fn() -> bool,
) -> Result<(History, Option<Vec<String>>), ScmError> {
    let checked = Checked::worktree(repo)?;
    let engine = Engine::current();
    let mut history = History::default();
    let mut next = Some(0);
    while let Some(offset) = next
        && history.len() < count
    {
        let limit = (count - history.len()).min(GRAPH_PAGE);
        history.extend(engine.graph(&checked, source, offset, limit, stop)?);
        next = history.next();
    }
    let branches = match engine.refs(&checked, stop) {
        Ok(refs) => Some(
            refs.branches
                .into_iter()
                .map(|branch| branch.name)
                .collect(),
        ),
        Err(error) => {
            warn!(%error, workdir = %repo.workdir().display(), "could not list the branches the graph can walk");
            None
        }
    };
    Ok((history, branches))
}

/// Who runs a lane's reads: a thread of its own, or, in tests, the asking thread at once, the
/// test by hand, or nobody, as when no thread can start.
enum Runner {
    Thread,
    #[cfg(test)]
    Inline,
    #[cfg(test)]
    Manual(Sender<Job>, Receiver<Job>),
    #[cfg(test)]
    Failing,
}

impl Runner {
    fn run(&self, job: Job) -> io::Result<()> {
        match self {
            Self::Thread => thread::Builder::new()
                .name(THREAD_NAME.to_owned())
                .spawn(job)
                .map(drop),
            #[cfg(test)]
            Self::Inline => {
                job();
                Ok(())
            }
            #[cfg(test)]
            Self::Manual(jobs, _) => {
                jobs.try_send(job).unwrap();
                Ok(())
            }
            #[cfg(test)]
            Self::Failing => Err(io::Error::other(tests::NO_THREAD)),
        }
    }
}

pub(crate) struct ScmReads {
    runner: Runner,
    status: Lane<StatusAnswer>,
    sides: Lane<SidesAnswer>,
    conflict: Lane<ConflictAnswer>,
    files: Lane<FilesAnswer>,
    graph: Lane<GraphAnswer>,
    /// One write at a time: none is asked while another is under way.
    write: Lane<Written>,
    /// Counts what the user asked to open, by diff or by merge, so only the newest opens.
    opened: u64,
    /// Which open the newest read of each lane is for, `None` for one that opens nothing new.
    sides_open: Option<u64>,
    conflict_open: Option<u64>,
}

impl Default for ScmReads {
    #[cfg(not(test))]
    fn default() -> Self {
        Self::with_runner(Runner::Thread)
    }

    /// Reads on the asking thread, so a test sees what a read changed as soon as it asked.
    #[cfg(test)]
    fn default() -> Self {
        Self::with_runner(Runner::Inline)
    }
}

impl ScmReads {
    fn with_runner(runner: Runner) -> Self {
        #[cfg(test)]
        caudra_engine::run_in_process();
        Self {
            runner,
            status: Lane::new(STATUS_READ),
            sides: Lane::new(SIDES_READ),
            conflict: Lane::new(CONFLICT_READ),
            files: Lane::new(FILES_READ),
            graph: Lane::new(GRAPH_READ),
            write: Lane::new(WRITE),
            opened: 0,
            sides_open: None,
            conflict_open: None,
        }
    }

    /// Counts a new open when `opens`, answering which open a read is for.
    fn open(&mut self, opens: bool) -> Option<u64> {
        opens.then(|| {
            self.opened += 1;
            self.opened
        })
    }

    /// Whether a read for `open` may still open what it read: no open was asked since.
    fn still_open(&self, open: Option<u64>) -> bool {
        open.is_none_or(|open| open == self.opened)
    }

    #[cfg(test)]
    pub(crate) fn manual() -> Self {
        let (jobs, queued) = channel::unbounded();
        Self::with_runner(Runner::Manual(jobs, queued))
    }

    #[cfg(test)]
    pub(crate) fn threaded() -> Self {
        Self::with_runner(Runner::Thread)
    }

    /// Asks for the status of `repo`, its branch, upstream page and operation, and for what
    /// stands at each path a discard of its unstaged changes covers.
    pub(crate) fn ask_status(&mut self, repo: &Repo) {
        let repo = repo.clone();
        self.status.ask(&self.runner, move |run| match run {
            Run::Until(stop) => {
                let read = Engine::current().status(&Checked::worktree(&repo)?, stop)?;
                let seen = repo.seen(&discarded_paths(&read.changes))?;
                Ok((Arc::unwrap_or_clone(read), seen))
            }
            Run::Unstarted(error) => Err(unstarted_error(error)),
        });
    }

    /// Asks for a status that answers `answer`, as if the engine had read it.
    #[cfg(test)]
    pub(crate) fn ask_status_answering(&mut self, answer: StatusAnswer) {
        self.status.ask(&self.runner, move |_| answer);
    }

    /// Asks for both sides of what `opening` opens, as bytes.
    pub(crate) fn ask_sides(&mut self, repo: &Repo, opening: Opening) {
        self.sides_open = self.open(!matches!(opening, Opening::Reread { .. }));
        let repo = repo.clone();
        self.sides.ask(&self.runner, move |run| {
            let read = match run {
                Run::Until(stop) => Checked::worktree(&repo)
                    .and_then(|checked| {
                        Engine::current().sides(&checked, opening.sides(), None, stop)
                    })
                    .map(|sides| (sides.old, sides.new)),
                Run::Unstarted(error) => Err(unstarted_error(error)),
            };
            (opening, read)
        });
    }

    /// Asks for the merge stages of the path `conflicting` names and the file on disk a
    /// resolution replaces.
    pub(crate) fn ask_conflict(&mut self, repo: &Repo, conflicting: Conflicting) {
        self.conflict_open = self.open(matches!(conflicting, Conflicting::Open(_)));
        let repo = repo.clone();
        self.conflict.ask(&self.runner, move |run| {
            let read = match run {
                Run::Until(stop) => conflict(&repo, conflicting.relative(), stop),
                Run::Unstarted(error) => Err(unstarted_error(error).into()),
            };
            (conflicting, read)
        });
    }

    /// Asks for what `of` changed, to open under `key`.
    pub(crate) fn ask_files(&mut self, repo: &Repo, key: String, of: FilesOf) {
        let repo = repo.clone();
        self.files.ask(&self.runner, move |run| {
            let read = match run {
                Run::Until(stop) => Checked::worktree(&repo).and_then(|checked| match &of {
                    FilesOf::Commit(id) => Engine::current()
                        .commit(&checked, id, stop)
                        .map(|read| read.files),
                    FilesOf::Range(range) => {
                        Engine::current().range_files(&checked, &range.base, &range.head, stop)
                    }
                }),
                Run::Unstarted(error) => Err(unstarted_error(error)),
            };
            (key, read)
        });
    }

    /// Asks for the first `count` commits of the history `source` names, and the local branches,
    /// in place of any graph read asked before.
    pub(crate) fn ask_history(&mut self, repo: &Repo, source: &HistorySource, count: usize) {
        let (repo, source) = (repo.clone(), source.clone());
        self.graph.ask(&self.runner, move |run| {
            GraphAnswer::Listed(match run {
                Run::Until(stop) => listed(&repo, &source, count, stop),
                Run::Unstarted(error) => Err(unstarted_error(error)),
            })
        });
    }

    /// Asks for the page of the history `source` names from the commit `next`, unless a graph
    /// read already owes an answer, which this would stop. Answers whether it asked.
    pub(crate) fn ask_page(&mut self, repo: &Repo, source: &HistorySource, next: usize) -> bool {
        if self.is_graph_pending() {
            return false;
        }
        let (repo, source) = (repo.clone(), source.clone());
        self.graph.ask(&self.runner, move |run| GraphAnswer::Page {
            next,
            page: match run {
                Run::Until(stop) => Checked::worktree(&repo).and_then(|checked| {
                    Engine::current().graph(&checked, &source, next, GRAPH_PAGE, stop)
                }),
                Run::Unstarted(error) => Err(unstarted_error(error)),
            },
        });
        true
    }

    pub(crate) fn landed_graph(&mut self) -> Option<GraphAnswer> {
        self.graph.landed()
    }

    pub(crate) fn landed_status(&mut self) -> Option<StatusAnswer> {
        self.status.landed()
    }

    /// The sides asked for last, once they landed, unless what they open is no longer the newest
    /// open asked.
    pub(crate) fn landed_sides(&mut self) -> Option<SidesAnswer> {
        let landed = self.sides.landed()?;
        self.still_open(self.sides_open).then_some(landed)
    }

    /// The conflict asked for last, once it landed, unless what it opens is no longer the newest
    /// open asked.
    pub(crate) fn landed_conflict(&mut self) -> Option<ConflictAnswer> {
        let landed = self.conflict.landed()?;
        self.still_open(self.conflict_open).then_some(landed)
    }

    pub(crate) fn landed_files(&mut self) -> Option<FilesAnswer> {
        self.files.landed()
    }

    /// Asks for `write` to be done in `repo`, unless another write is still under way. Answers
    /// whether it asked.
    pub(crate) fn ask_write(&mut self, repo: &Repo, write: Write) -> bool {
        if self.write.pending {
            return false;
        }
        let repo = repo.clone();
        self.write.ask(&self.runner, move |run| match run {
            Run::Until(_) => write.run(&repo, None),
            Run::Unstarted(error) => write.run(&repo, Some(error)),
        });
        true
    }

    /// The write asked for last, once it is done.
    pub(crate) fn landed_write(&mut self) -> Option<Written> {
        self.write.landed()
    }

    /// Whether a write is under way.
    pub(crate) fn is_writing(&self) -> bool {
        self.write.pending
    }

    /// Whether a read or a write owes an answer.
    pub(crate) fn is_pending(&self) -> bool {
        self.status.pending
            || self.sides.pending
            || self.conflict.pending
            || self.files.pending
            || self.graph.pending
            || self.write.pending
    }

    /// Whether a read of the commit graph owes an answer.
    pub(crate) fn is_graph_pending(&self) -> bool {
        self.graph.pending
    }

    /// Stops the read of the commit graph and forgets what it would answer.
    pub(crate) fn cancel_graph(&mut self) {
        self.graph.cancel();
    }

    /// Stops every read and forgets what they would answer, without waiting for them. A write
    /// asked for goes on, and its answer lands, since the user saw it accepted.
    pub(crate) fn cancel(&mut self) {
        self.status.cancel();
        self.sides.cancel();
        self.conflict.cancel();
        self.files.cancel();
        self.graph.cancel();
    }

    /// Runs the oldest read asked on the calling thread, as its thread would.
    #[cfg(test)]
    pub(crate) fn finish_next(&self) {
        let Runner::Manual(_, queued) = &self.runner else {
            panic!("only a manual runner is driven by hand");
        };
        queued.try_recv().unwrap()();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) const NO_THREAD: &str = "no thread could start";
    const TEST_READ: &str = "test";
    const FIRST: usize = 1;
    const LAST: usize = 3;

    /// Asks for a read that reports the request it answers on `ran` and answers with it.
    fn ask_numbered(lane: &mut Lane<usize>, runner: &Runner, number: usize, ran: &Sender<usize>) {
        let ran = ran.clone();
        lane.ask(runner, move |_| {
            ran.try_send(number).unwrap();
            number
        });
    }

    #[test]
    fn requests_asked_before_the_lane_runs_leave_only_the_newest_to_run() {
        let runner = ScmReads::manual().runner;
        let mut lane = Lane::new(TEST_READ);
        let (ran, has_run) = channel::unbounded();
        let stops: Vec<_> = (FIRST..=LAST)
            .map(|number| {
                ask_numbered(&mut lane, &runner, number, &ran);
                Arc::clone(&lane.stop)
            })
            .collect();

        let Runner::Manual(_, jobs) = &runner else {
            unreachable!();
        };
        let job = jobs.try_recv().unwrap();
        assert!(jobs.try_recv().is_err());
        job();

        assert_eq!(has_run.try_recv(), Ok(LAST));
        assert!(has_run.try_recv().is_err());
        let stopped: Vec<bool> = stops
            .iter()
            .map(|stop| stop.load(Ordering::Relaxed))
            .collect();
        assert_eq!(stopped, [true, true, false]);
        assert_eq!(lane.landed(), Some(LAST));
        assert!(!lane.pending);
    }

    #[test]
    fn a_request_asked_while_one_runs_replaces_the_one_waiting_and_runs_next() {
        let runner = Runner::Thread;
        let mut lane = Lane::new(TEST_READ);
        let (ran, has_run) = channel::unbounded();
        let (started, has_started) = channel::bounded(1);
        let (release, released) = channel::bounded::<()>(1);
        lane.ask(&runner, move |run| {
            started.try_send(()).unwrap();
            released.recv_blocking().unwrap();
            let Run::Until(stop) = run else {
                unreachable!();
            };
            usize::from(stop())
        });
        has_started.recv_blocking().unwrap();
        for number in FIRST + 1..=LAST {
            ask_numbered(&mut lane, &runner, number, &ran);
        }

        release.try_send(()).unwrap();

        assert_eq!(has_run.recv_blocking(), Ok(LAST));
        while lane.pending {
            assert!(lane.landed().is_none_or(|answer| answer == LAST));
            thread::yield_now();
        }
        assert!(has_run.try_recv().is_err());
    }

    #[test]
    fn an_answer_landing_after_the_lane_asked_again_is_dropped_for_the_newer_one() {
        let reads = ScmReads::manual();
        let mut lane = Lane::new(TEST_READ);
        let (ran, _has_run) = channel::unbounded();
        ask_numbered(&mut lane, &reads.runner, FIRST, &ran);
        reads.finish_next();
        ask_numbered(&mut lane, &reads.runner, LAST, &ran);

        assert_eq!(lane.landed(), None);
        assert!(lane.pending);
        reads.finish_next();
        assert_eq!(lane.landed(), Some(LAST));
    }

    #[test]
    fn a_read_no_thread_started_for_lands_an_error_and_the_lane_asks_again() {
        let runner = Runner::Failing;
        let mut lane = Lane::new(TEST_READ);
        for number in FIRST..=LAST {
            lane.ask(&runner, move |run| match run {
                Run::Until(_) => Ok(number),
                Run::Unstarted(error) => Err(unstarted_error(error)),
            });
            assert!(matches!(
                lane.landed(),
                Some(Err(ScmError::Read(message))) if message == NO_THREAD
            ));
            assert!(!lane.pending);
        }
    }

    #[test]
    fn cancelling_forgets_the_request_waiting_and_the_answer_landed() {
        let reads = ScmReads::manual();
        let mut lane = Lane::new(TEST_READ);
        let (ran, has_run) = channel::unbounded();
        ask_numbered(&mut lane, &reads.runner, FIRST, &ran);
        reads.finish_next();
        ask_numbered(&mut lane, &reads.runner, LAST, &ran);
        let stop = Arc::clone(&lane.stop);

        lane.cancel();
        assert!(lock(&lane.shared).landed.is_none());
        reads.finish_next();

        assert!(stop.load(Ordering::Relaxed));
        assert_eq!(has_run.try_recv(), Ok(FIRST));
        assert!(has_run.is_empty());
        assert!(!lane.pending);
        assert_eq!(lane.landed(), None);
    }

    #[test]
    fn cancelling_stops_the_read_that_runs_and_drops_its_answer() {
        let runner = Runner::Thread;
        let mut lane = Lane::new(TEST_READ);
        let (started, has_started) = channel::bounded(1);
        let (release, released) = channel::bounded::<()>(1);
        lane.ask(&runner, move |run| {
            started.try_send(()).unwrap();
            released.recv_blocking().unwrap();
            let Run::Until(stop) = run else {
                unreachable!();
            };
            usize::from(stop())
        });
        has_started.recv_blocking().unwrap();

        lane.cancel();
        release.try_send(()).unwrap();
        while lock(&lane.shared).landed.is_none() {
            thread::yield_now();
        }

        assert_eq!(
            lock(&lane.shared)
                .landed
                .as_ref()
                .map(|landed| landed.answer),
            Some(FIRST)
        );
        assert_eq!(lane.landed(), None);
    }

    #[test]
    fn a_dropped_lane_stops_its_read() {
        let reads = ScmReads::manual();
        let mut lane = Lane::new(TEST_READ);
        lane.ask(
            &reads.runner,
            |run| matches!(run, Run::Until(stop) if stop()),
        );
        let stop = Arc::clone(&lane.stop);
        drop(lane);
        assert!(stop.load(Ordering::Relaxed));
    }
}
