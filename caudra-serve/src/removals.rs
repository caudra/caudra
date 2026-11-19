//! The worktrees being removed, and what of the server's ACP host they wait
//! for. A second removal of a worktree is refused while the first runs, the
//! host starts no session inside one until it is gone, and closes the idle
//! ones it has open there. One busy there, or starting, holds a removal off,
//! saved or not. A session another process starts there cannot be held
//! back, the same as under `caudra worktree remove`; it moves out once that
//! process closes it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_storage::id::SessionId;
use caudra_storage::paths::incremental_canonicalize;
use caudra_storage::sessions::{OpenSession, StoredCwd};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout_at};

pub(crate) const WORKTREE_WAIT: Duration = Duration::from_secs(5);

/// Closes the given sessions, all at once unless one is busy, or moves the
/// tabs of those another process owns to the main checkout given.
type CloseIdle = Box<dyn Fn(&[SessionId], Option<&Path>) -> IdleClose + Send>;

#[derive(Default)]
pub(crate) struct Removals {
    running: Mutex<Running>,
    ended: Notify,
    #[cfg(test)]
    waiting: Option<Box<dyn Fn(Wait) + Send + Sync>>,
}

/// A read's wait for a removal, as a test hears it.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    Began,
    Ended,
}

/// Tells the test hook a read's wait ended once dropped, however it ends.
#[cfg(test)]
struct Waiting<'a>(&'a (dyn Fn(Wait) + Send + Sync));

#[cfg(test)]
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        (self.0)(Wait::Ended);
    }
}

/// Each worktree being removed, and how many removals have ended, so a read
/// can tell one ended while it read.
#[derive(Default)]
struct Running {
    removing: Vec<Claimed>,
    using: HashMap<PathBuf, Use>,
    queued: Vec<Arc<Request>>,
    ended: u64,
}

/// A worktree being removed, as claimed and as judged, and the saved
/// sessions it moves out, recorded before git deletes anything, so one
/// whose directory only leads into it through a symlink still counts once
/// that symlink dangles.
struct Claimed {
    root: PathBuf,
    resolved: PathBuf,
    moving: Vec<SessionId>,
}

/// Why a read of a session's directory gave no answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unsettled<E> {
    Read(E),
    /// A removal was still moving the session when the wait ran out.
    Moving,
}

/// A session's directory as written and with each symlink in it resolved,
/// so it counts as inside a worktree however either leads there.
pub(crate) struct Working {
    written: PathBuf,
    resolved: PathBuf,
}

/// One worktree's removal, which ends when this is dropped.
#[must_use]
pub(crate) struct Removing {
    removals: Arc<Removals>,
    root: PathBuf,
}

#[must_use]
pub(crate) struct Using {
    removals: Arc<Removals>,
    root: PathBuf,
}

#[derive(PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
}

enum Use {
    Readers(usize),
    Writer,
}

struct Request {
    root: PathBuf,
    access: Access,
    removed: AtomicBool,
}

struct Queued {
    removals: Arc<Removals>,
    request: Arc<Request>,
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.removals
            .running()
            .queued
            .retain(|request| !Arc::ptr_eq(request, &self.request));
        self.removals.ended.notify_waiters();
    }
}

/// The host refusing its new starts inside a worktree, until dropped.
#[must_use]
pub struct HostClaim {
    close_idle: CloseIdle,
}

/// How the host answered a removal asking it to close its sessions inside
/// the worktree.
#[derive(Debug, PartialEq, Eq)]
pub enum IdleClose {
    /// Each is closed, its lease free.
    Closed,
    /// The host closed none, since sessions asked about still run in the
    /// worktree.
    Busy(Holders),
    /// Some had not closed by the time the removal stopped waiting, as the
    /// host said after.
    StillClosing(Holders),
    /// The host is stopping, and keeps every session until it has stopped.
    Stopping,
    /// Each left the worktree: these by their owner moving their tab out of
    /// it in place, so they keep their lease and save where they moved to,
    /// and the rest by closing.
    Moved(Vec<SessionId>),
}

/// The sessions asked about that the host still has open in the worktree.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Holders {
    /// Run a turn, wait on their client, or are starting.
    pub working: Vec<SessionId>,
    /// Closed, but have not stopped yet.
    pub stopping: Vec<SessionId>,
    /// Idle, or doing what the host could not say in time.
    pub open: Vec<SessionId>,
}

impl Holders {
    /// Open, doing what the host did not say.
    pub fn open(open: Vec<SessionId>) -> Self {
        Self {
            open,
            ..Self::default()
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.working.is_empty() && self.stopping.is_empty() && self.open.is_empty()
    }
}

impl Removals {
    /// Removals that call `waiting` as a read starts to wait for one, and
    /// as that wait ends.
    #[cfg(test)]
    pub(crate) fn hearing(waiting: impl Fn(Wait) + Send + Sync + 'static) -> Self {
        Self {
            waiting: Some(Box::new(waiting)),
            ..Self::default()
        }
    }

    /// Marks the worktree at `root` as being removed, `None` while it already
    /// is.
    pub(crate) fn claim(self: &Arc<Self>, root: &Path) -> Option<Removing> {
        let resolved = judged(root);
        let mut running = self.running();
        if running
            .removing
            .iter()
            .any(|claimed| overlaps(&claimed.resolved, &resolved))
            || running.using.keys().any(|used| overlaps(used, &resolved))
        {
            return None;
        }
        for request in &running.queued {
            if overlaps(&request.root, &resolved) {
                request.removed.store(true, Ordering::Relaxed);
            }
        }
        running.removing.push(Claimed {
            root: root.to_path_buf(),
            resolved,
            moving: Vec::new(),
        });
        drop(running);
        self.ended.notify_waiters();
        Some(Removing {
            removals: Arc::clone(self),
            root: root.to_path_buf(),
        })
    }

    pub(crate) async fn use_worktree(
        self: &Arc<Self>,
        root: &Path,
        access: Access,
    ) -> Option<Using> {
        let deadline = Instant::now() + WORKTREE_WAIT;
        let queued = Queued {
            removals: Arc::clone(self),
            request: Arc::new(Request {
                root: judged(root),
                access,
                removed: AtomicBool::new(false),
            }),
        };
        self.running().queued.push(Arc::clone(&queued.request));
        self.ended.notify_waiters();
        let request = &queued.request;
        loop {
            let mut woken = pin!(self.ended.notified());
            woken.as_mut().enable();
            {
                let mut running = self.running();
                if request.removed.load(Ordering::Relaxed)
                    || running
                        .removing
                        .iter()
                        .any(|claimed| overlaps(&request.root, &claimed.resolved))
                    || Instant::now() >= deadline
                {
                    return None;
                }
                let busy = running.using.iter().any(|(used, usage)| {
                    overlaps(used, &request.root)
                        && (request.access == Access::Write || matches!(usage, Use::Writer))
                });
                let earlier = running
                    .queued
                    .iter()
                    .take_while(|earlier| !Arc::ptr_eq(earlier, request))
                    .any(|earlier| {
                        !earlier.removed.load(Ordering::Relaxed)
                            && overlaps(&earlier.root, &request.root)
                            && (request.access == Access::Write || earlier.access == Access::Write)
                    });
                if !busy && !earlier {
                    running
                        .using
                        .entry(request.root.clone())
                        .and_modify(|usage| {
                            if let Use::Readers(count) = usage {
                                *count += 1;
                            }
                        })
                        .or_insert(match request.access {
                            Access::Read => Use::Readers(1),
                            Access::Write => Use::Writer,
                        });
                    return Some(Using {
                        removals: Arc::clone(self),
                        root: request.root.clone(),
                    });
                }
            }
            timeout_at(deadline, woken).await.ok()?;
        }
    }

    pub(crate) fn is_removing(&self, root: &Path) -> bool {
        self.running()
            .removing
            .iter()
            .any(|claimed| overlaps(root, &claimed.resolved))
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_writer(&self, root: &Path) {
        let root = judged(root);
        loop {
            let mut woken = pin!(self.ended.notified());
            woken.as_mut().enable();
            if self
                .running()
                .queued
                .iter()
                .any(|request| request.root == root && request.access == Access::Write)
            {
                return;
            }
            woken.await;
        }
    }

    /// Where `read` answers `session` works once no removal is moving it,
    /// so one that a removal moves is read once it has moved, or stayed. A
    /// removal that ends while it reads has it read again. Gives up once
    /// `within` has passed with a removal still moving it. Waits without a
    /// thread, so a caller that drops it leaves nothing waiting. A remote
    /// session works nowhere a removal here reaches.
    pub(crate) async fn settled<E, F>(
        &self,
        session: SessionId,
        within: Duration,
        mut read: impl FnMut() -> F,
    ) -> Result<Option<StoredCwd>, Unsettled<E>>
    where
        F: Future<Output = Result<Option<StoredCwd>, E>>,
    {
        let deadline = Instant::now() + within;
        let mut ended = self.running().ended;
        loop {
            let stored = read().await.map_err(Unsettled::Read)?;
            let working = stored
                .as_ref()
                .filter(|stored| !stored.remote)
                .map(|stored| Working::new(Path::new(&stored.cwd)));
            let mut woken = pin!(self.ended.notified());
            woken.as_mut().enable();
            {
                let running = self.running();
                if running.ended != ended {
                    ended = running.ended;
                    continue;
                }
                if !running.moves(session, working.as_ref()) {
                    return Ok(stored);
                }
            }
            #[cfg(test)]
            let _waiting = self.waiting.as_deref().map(|waiting| {
                waiting(Wait::Began);
                Waiting(waiting)
            });
            timeout_at(deadline, woken)
                .await
                .map_err(|_| Unsettled::Moving)?;
            ended = self.running().ended;
        }
    }

    fn running(&self) -> MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Running {
    /// Whether a removal running is moving `session`, recorded as moving it
    /// or working where it was read to work.
    fn moves(&self, session: SessionId, working: Option<&Working>) -> bool {
        self.removing.iter().any(|claimed| {
            claimed.moving.contains(&session)
                || working.is_some_and(|working| {
                    working.below(&[&claimed.root, &claimed.resolved]).is_some()
                })
        })
    }
}

impl Removing {
    /// Records `sessions` as the saved ones this removal moves out.
    pub(crate) fn moving(&self, sessions: impl IntoIterator<Item = SessionId>) {
        let mut running = self.removals.running();
        if let Some(claimed) = running
            .removing
            .iter_mut()
            .find(|claimed| claimed.root == self.root)
        {
            claimed.moving.extend(sessions);
        }
    }
}

impl Drop for Removing {
    fn drop(&mut self) {
        let mut running = self.removals.running();
        running.removing.retain(|claimed| claimed.root != self.root);
        running.ended += 1;
        drop(running);
        self.removals.ended.notify_waiters();
    }
}

impl Drop for Using {
    fn drop(&mut self) {
        let mut running = self.removals.running();
        if let Some(Use::Readers(count)) = running.using.get_mut(&self.root)
            && *count > 1
        {
            *count -= 1;
        } else {
            running.using.remove(&self.root);
        }
        drop(running);
        self.removals.ended.notify_waiters();
    }
}

fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

impl HostClaim {
    /// A claim the host keeps while `close_idle` lives, which closes the
    /// sessions it is given, all at once unless one is busy, or moves the
    /// tabs their owners have to the main checkout given, and answers once
    /// each has left.
    pub fn new(
        close_idle: impl Fn(&[SessionId], Option<&Path>) -> IdleClose + Send + 'static,
    ) -> Self {
        Self {
            close_idle: Box::new(close_idle),
        }
    }

    pub fn close_idle(&self, sessions: &[SessionId], destination: Option<&Path>) -> IdleClose {
        (self.close_idle)(sessions, destination)
    }
}

/// The host's sessions, among `open`, working inside the worktree at
/// `root`, each counted where its directory is written or leads now, as the
/// host refuses a start inside a claimed worktree, apart from those below
/// `except`. One with no directory, a stored session the host deletes,
/// holds nothing by path.
pub(crate) fn inside(open: Vec<OpenSession>, root: &Path, except: &[&Path]) -> Vec<SessionId> {
    let resolved = judged(root);
    open.into_iter()
        .filter(|session| {
            session.cwd.as_deref().is_some_and(|cwd| {
                let working = Working::new(cwd);
                working.below(&[root, &resolved]).is_some() && working.below(except).is_none()
            })
        })
        .map(|session| session.id)
        .collect()
}

impl Working {
    pub(crate) fn new(cwd: &Path) -> Self {
        Self {
            written: cwd.to_path_buf(),
            resolved: judged(cwd),
        }
    }

    /// Where it is inside the first of `roots` it is in, where it leads,
    /// else as written.
    pub(crate) fn below(&self, roots: &[&Path]) -> Option<&Path> {
        [&self.resolved, &self.written]
            .into_iter()
            .find_map(|path| roots.iter().find_map(|root| path.strip_prefix(root).ok()))
    }
}

/// Where a session working in `cwd` counts as working: at its path with each
/// symlink resolved in turn, so a path through one counts where it leads,
/// and a part deleted since counts as written.
pub(crate) fn judged(cwd: &Path) -> PathBuf {
    incremental_canonicalize(cwd).unwrap_or_else(|| cwd.to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::Duration;

    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::{OpenSession, StoredCwd};
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::{Access, Removals, Unsettled, WORKTREE_WAIT, Wait, inside};

    const WORKTREE: &str = "worktree";
    const OUTSIDE: &str = "outside";
    const LINK: &str = "link";
    const NESTED: &str = "src";
    const GONE: &str = "gone/deeper";
    const HELD: &str = "a session the host has inside the worktree must hold it";
    const READ_BEFORE_MOVED: &str =
        "a directory a removal is moving must be read only once it has moved";
    const HEARD_WITHIN: Duration = Duration::from_secs(30);
    const SHORT_WAIT: Duration = Duration::from_millis(20);
    const LEFT_WAITING: &str = "a read dropped while it waits must leave nothing waiting";

    struct Layout {
        _temp: TempDir,
        #[cfg(unix)]
        base: PathBuf,
        worktree: PathBuf,
        outside: PathBuf,
    }

    fn layout() -> Layout {
        let temp = TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let worktree = base.join(WORKTREE);
        let outside = base.join(OUTSIDE);
        fs::create_dir(&worktree).unwrap();
        fs::create_dir(&outside).unwrap();
        Layout {
            _temp: temp,
            #[cfg(unix)]
            base,
            worktree,
            outside,
        }
    }

    fn open_in(cwd: Option<PathBuf>) -> (SessionId, Vec<OpenSession>) {
        let id = SessionId::generate();
        (id, vec![OpenSession { id, cwd }])
    }

    #[test]
    fn a_worktree_is_claimed_once_until_its_removal_ends() {
        let layout = layout();
        let removals = Arc::new(Removals::default());

        let first = removals.claim(&layout.worktree).unwrap();

        assert!(removals.claim(&layout.worktree).is_none());
        drop(first);
        assert!(removals.claim(&layout.worktree).is_some());
    }

    #[test_case("" ; "at_its_root")]
    #[test_case(GONE ; "in_a_deleted_directory")]
    fn a_host_session_inside_the_worktree_holds_it(below: &str) {
        let layout = layout();
        let (id, open) = open_in(Some(layout.worktree.join(below)));

        assert_eq!(inside(open, &layout.worktree, &[]), [id], "{HELD}");
    }

    #[test]
    fn a_host_session_elsewhere_or_without_a_directory_holds_nothing() {
        let layout = layout();
        let (_, mut open) = open_in(Some(layout.outside.clone()));
        open.extend(open_in(None).1);

        assert!(inside(open, &layout.worktree, &[]).is_empty());
    }

    #[test]
    fn a_host_session_below_an_excepted_folder_holds_nothing() {
        let layout = layout();
        let excepted = layout.worktree.join(NESTED);
        let (_, mut open) = open_in(Some(excepted.join(GONE)));
        let (id, beside) = open_in(Some(layout.worktree.clone()));
        open.extend(beside);

        assert_eq!(inside(open, &layout.worktree, &[&excepted]), [id], "{HELD}");
    }

    /// A session counts where its directory leads, through a symlink into
    /// the worktree, and where it is written, through a symlink in the
    /// worktree out of it, as the host refuses a start there.
    #[cfg(unix)]
    #[test_case("link" ; "through_a_symlink_into_it")]
    #[test_case("link/gone/deeper" ; "through_a_symlink_into_it_then_a_deleted_directory")]
    #[test_case("worktree/link" ; "through_a_symlink_in_it_out_of_it")]
    fn a_session_counts_where_it_is_written_or_leads(through: &str) {
        let layout = layout();
        symlink(&layout.worktree, layout.base.join(LINK)).unwrap();
        symlink(&layout.outside, layout.worktree.join(LINK)).unwrap();
        let (id, open) = open_in(Some(layout.base.join(through)));

        assert_eq!(inside(open, &layout.worktree, &[]), [id], "{HELD}");
    }

    /// What a removal still running has its sessions in, and where it moves
    /// them, read as the session database answers.
    struct Stored {
        cwd: Mutex<String>,
        remote: bool,
        reads: mpsc::Sender<()>,
    }

    impl Stored {
        fn read(&self) -> Result<Option<StoredCwd>, Infallible> {
            let cwd = self.cwd.lock().unwrap().clone();
            let _ = self.reads.send(());
            Ok(Some(StoredCwd {
                cwd,
                remote: self.remote,
            }))
        }

        fn moved(&self, to: &Path) {
            *self.cwd.lock().unwrap() = to.to_string_lossy().into_owned();
        }
    }

    fn stored(cwd: &Path) -> (Stored, mpsc::Receiver<()>) {
        let (reads, read) = mpsc::channel();
        let stored = Stored {
            cwd: Mutex::new(cwd.to_string_lossy().into_owned()),
            remote: false,
            reads,
        };
        (stored, read)
    }

    fn local(cwd: &Path) -> Option<StoredCwd> {
        Some(StoredCwd {
            cwd: cwd.to_string_lossy().into_owned(),
            remote: false,
        })
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test_case(Access::Read; "writer_waits_for_read")]
    #[test_case(Access::Write; "reader_waits_for_write")]
    fn worktree_access_waits_and_wakes(held: Access) {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        block_on(async {
            let next = if held == Access::Read {
                Access::Write
            } else {
                Access::Read
            };
            let claim = removals.use_worktree(&layout.worktree, held).await.unwrap();
            let mut waiter = Box::pin(removals.use_worktree(&layout.worktree, next));
            assert!(future::poll_once(&mut waiter).await.is_none());
            drop(claim);
            assert!(waiter.await.is_some());
        });
    }

    #[test_case((); "writer_precedes_later_readers")]
    fn waiting_writer_is_not_starved_by_reads(_: ()) {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        block_on(async {
            let reader = removals
                .use_worktree(&layout.worktree, Access::Read)
                .await
                .unwrap();
            let mut writer = Box::pin(removals.use_worktree(&layout.worktree, Access::Write));
            assert!(future::poll_once(&mut writer).await.is_none());
            let mut readers = Vec::new();
            for _ in 0..32 {
                let mut reader = Box::pin(removals.use_worktree(&layout.worktree, Access::Read));
                assert!(future::poll_once(&mut reader).await.is_none());
                readers.push(reader);
            }
            assert!(
                removals
                    .use_worktree(&layout.outside, Access::Write)
                    .await
                    .is_some()
            );
            drop(reader);
            let writer = writer.await.unwrap();
            for reader in &mut readers {
                assert!(future::poll_once(reader).await.is_none());
            }
            drop(writer);
            for reader in readers {
                assert!(reader.await.is_some());
            }
        });
    }

    #[test_case(false; "removal_remains_active")]
    #[test_case(true; "removal_ends_before_waiter_wakes")]
    fn removal_cancels_queued_access(finished: bool) {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        block_on(async {
            let reader = removals
                .use_worktree(&layout.worktree, Access::Read)
                .await
                .unwrap();
            let mut writer = Box::pin(removals.use_worktree(&layout.worktree, Access::Write));
            assert!(future::poll_once(&mut writer).await.is_none());
            drop(reader);
            let removing = removals.claim(&layout.worktree).unwrap();
            let _removing = if finished {
                drop(removing);
                None
            } else {
                Some(removing)
            };
            assert!(writer.await.is_none());
        });
    }

    #[test_case(false; "cancelled_writer_releases_readers")]
    #[test_case(true; "deadline_releases_readers")]
    fn abandoned_writer_does_not_block_new_reads(expired: bool) {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(async {
                let _reader = removals
                    .use_worktree(&layout.worktree, Access::Read)
                    .await
                    .unwrap();
                let mut writer = Box::pin(removals.use_worktree(&layout.worktree, Access::Write));
                assert!(future::poll_once(&mut writer).await.is_none());
                if expired {
                    tokio::time::advance(WORKTREE_WAIT).await;
                    assert!(writer.await.is_none());
                } else {
                    drop(writer);
                }
                assert!(
                    removals
                        .use_worktree(&layout.worktree, Access::Read)
                        .await
                        .is_some()
                );
            });
    }

    /// Removals whose reads say on `waits` that they began to wait.
    fn heard() -> (Arc<Removals>, mpsc::Receiver<Wait>) {
        let (waits, waiting) = mpsc::channel();
        let removals = Removals::hearing(move |wait| {
            let _ = waits.send(wait);
        });
        (Arc::new(removals), waiting)
    }

    /// A directory inside a worktree being removed, however the worktree was
    /// claimed, is read again once that removal has moved it, never before.
    #[test_case(false ; "as_claimed")]
    #[cfg_attr(unix, test_case(true ; "claimed_through_a_symlink"))]
    fn a_directory_a_removal_is_moving_is_read_once_it_has_moved(through_link: bool) {
        let layout = layout();
        let claimed = if through_link {
            #[cfg(unix)]
            symlink(&layout.worktree, layout.base.join(LINK)).unwrap();
            layout.worktree.with_file_name(LINK)
        } else {
            layout.worktree.clone()
        };
        let (removals, waiting) = heard();
        let removing = removals.claim(&claimed).unwrap();
        let (stored, _read) = stored(&layout.worktree.join(NESTED));

        thread::scope(|scope| {
            let settled = scope.spawn(|| {
                block_on(removals.settled(SessionId::generate(), HEARD_WITHIN, || {
                    future::ready(stored.read())
                }))
            });
            assert_eq!(waiting.recv_timeout(HEARD_WITHIN), Ok(Wait::Began));
            stored.moved(&layout.outside);
            drop(removing);

            assert_eq!(
                settled.join().unwrap(),
                Ok(local(&layout.outside)),
                "{READ_BEFORE_MOVED}"
            );
        });
    }

    /// A removal that ends while the directory is read has it read again,
    /// since what was read may predate the move.
    #[test]
    fn a_removal_that_ends_during_the_read_has_it_read_again() {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        let removing = Mutex::new(Some(removals.claim(&layout.worktree).unwrap()));
        let (stored, _read) = stored(&layout.worktree);
        let first = AtomicBool::new(true);

        let settled = block_on(removals.settled(SessionId::generate(), HEARD_WITHIN, || {
            let read = future::ready(stored.read());
            if first.swap(false, Ordering::SeqCst) {
                stored.moved(&layout.outside);
                drop(removing.lock().unwrap().take());
            }
            read
        }));

        assert_eq!(settled, Ok(local(&layout.outside)), "{READ_BEFORE_MOVED}");
    }

    /// A session a removal records as moving is read once it has moved,
    /// even once git has deleted the worktree that the symlink its
    /// directory goes through led into, so that its path leads nowhere.
    #[cfg(unix)]
    #[test]
    fn a_session_a_removal_moves_is_read_once_moved_though_its_symlink_dangles() {
        let layout = layout();
        let alias = layout.base.join(LINK);
        symlink(&layout.worktree, &alias).unwrap();
        let (removals, waiting) = heard();
        let session = SessionId::generate();
        let removing = removals.claim(&layout.worktree).unwrap();
        removing.moving([session]);
        fs::remove_dir_all(&layout.worktree).unwrap();
        let (stored, _read) = stored(&alias.join(NESTED));

        thread::scope(|scope| {
            let settled = scope.spawn(|| {
                block_on(removals.settled(session, HEARD_WITHIN, || future::ready(stored.read())))
            });
            assert_eq!(waiting.recv_timeout(HEARD_WITHIN), Ok(Wait::Began));
            stored.moved(&layout.outside);
            drop(removing);

            assert_eq!(
                settled.join().unwrap(),
                Ok(local(&layout.outside)),
                "{READ_BEFORE_MOVED}"
            );
        });
    }

    /// A read gives up, saying so, once its wait runs out with a removal
    /// still moving the session.
    #[test]
    fn a_read_gives_up_once_its_wait_runs_out_with_the_session_still_moving() {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        let _removing = removals.claim(&layout.worktree).unwrap();
        let (stored, _read) = stored(&layout.worktree.join(NESTED));

        let settled = block_on(removals.settled(SessionId::generate(), SHORT_WAIT, || {
            future::ready(stored.read())
        }));

        assert_eq!(settled, Err(Unsettled::Moving));
    }

    /// A read dropped while it waits for a removal, as a page that hangs up
    /// drops it, stops waiting then, and reads nothing once the removal
    /// ends.
    #[test]
    fn a_read_dropped_while_it_waits_leaves_nothing_waiting() {
        let layout = layout();
        let (removals, waiting) = heard();
        let removing = removals.claim(&layout.worktree).unwrap();
        let (stored, read) = stored(&layout.worktree.join(NESTED));
        let runtime = Builder::new_current_thread().enable_time().build().unwrap();

        let mut settling = Box::pin(removals.settled(SessionId::generate(), HEARD_WITHIN, || {
            future::ready(stored.read())
        }));
        let pending = runtime.block_on(future::poll_once(&mut settling)).is_none();
        drop(settling);
        let heard: Vec<Wait> = waiting.try_iter().collect();
        drop(removing);

        assert!(pending);
        assert_eq!(heard, [Wait::Began, Wait::Ended], "{LEFT_WAITING}");
        assert_eq!(read.try_iter().count(), 1);
    }

    /// A remote session works nowhere a removal here reaches, so its read
    /// waits for none, though its directory reads like one in the worktree.
    #[test]
    fn a_remote_sessions_directory_is_read_at_once_during_a_removal() {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        let _removing = removals.claim(&layout.worktree).unwrap();
        let (mut stored, _read) = stored(&layout.worktree.join(NESTED));
        stored.remote = true;

        let settled = block_on(removals.settled(SessionId::generate(), SHORT_WAIT, || {
            future::ready(stored.read())
        }));

        assert_eq!(settled, stored.read().map_err(Unsettled::Read));
    }

    #[test]
    fn a_directory_no_removal_covers_is_read_at_once() {
        let layout = layout();
        let removals = Arc::new(Removals::default());
        let _removing = removals.claim(&layout.worktree).unwrap();
        let (stored, read) = stored(&layout.outside);

        let settled = block_on(removals.settled(SessionId::generate(), HEARD_WITHIN, || {
            future::ready(stored.read())
        }));

        assert_eq!(settled, Ok(local(&layout.outside)));
        assert_eq!(read.try_iter().count(), 1);
    }

    /// A worktree removed through `link` holds a session where the link
    /// leads.
    #[cfg(unix)]
    #[test]
    fn a_removal_through_a_symlink_covers_where_it_leads() {
        let layout = layout();
        let link = layout.base.join(LINK);
        symlink(&layout.worktree, &link).unwrap();
        let (id, open) = open_in(Some(layout.worktree.clone()));

        assert_eq!(inside(open, &link, &[]), [id], "{HELD}");
    }
}
