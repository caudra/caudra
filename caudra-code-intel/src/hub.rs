use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak},
    thread,
    time::{Duration, Instant},
};

use arc_swap::{ArcSwap, ArcSwapOption};
use tracing::warn;

use crate::{
    error::IntelError,
    model::Status,
    root::{Root, RootHandle},
    worker::{self, Shared},
};

/// Roots the process-wide hub keeps indexed at once.
pub const MAX_ROOTS: usize = 8;
/// How long the disk has to stay quiet before its snapshot is rebuilt unasked.
const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(300);
/// How long a root no handle holds stays indexed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often the hub looks for roots idle past the timeout.
const SWEEP_EVERY: Duration = Duration::from_secs(60);
const SWEEP_THREAD_NAME: &str = "code-intel-sweep";

static HUB: LazyLock<CodeIntelHub> = LazyLock::new(|| CodeIntelHub::new(MAX_ROOTS));

/// The hub every surface of this process shares.
pub fn hub() -> &'static CodeIntelHub {
    &HUB
}

/// Indexed roots, each kept until [`CodeIntelHub::forget`], until no handle has held it for the
/// idle timeout, or until a new root needs its place while no handle to it is held.
pub struct CodeIntelHub {
    max_roots: usize,
    debounce: Duration,
    idle: Duration,
    roots: Arc<Mutex<Roots>>,
}

#[derive(Default)]
struct Roots {
    leases: HashMap<PathBuf, Lease>,
    clock: u64,
    /// Whether a thread sweeps idle roots out.
    sweeping: bool,
}

struct Lease {
    root: Arc<Root>,
    leased_at: u64,
    /// When a handle to the root was last known to be held.
    used_at: Instant,
}

impl Roots {
    /// Drops every root no handle has held for `idle`. A root a handle holds now counts as used.
    fn sweep(&mut self, now: Instant, idle: Duration) {
        self.leases.retain(|_, lease| {
            if Arc::strong_count(&lease.root) > 1 {
                lease.used_at = now;
            }
            now.saturating_duration_since(lease.used_at) < idle
        });
    }
}

fn lock(roots: &Mutex<Roots>) -> MutexGuard<'_, Roots> {
    roots.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sweeps `roots` every [`SWEEP_EVERY`] until none is left or the hub is gone.
fn sweep_until_empty(roots: &Weak<Mutex<Roots>>, idle: Duration) {
    loop {
        thread::sleep(SWEEP_EVERY);
        let Some(roots) = roots.upgrade() else {
            return;
        };
        let mut roots = lock(&roots);
        roots.sweep(Instant::now(), idle);
        if roots.leases.is_empty() {
            roots.sweeping = false;
            return;
        }
    }
}

impl CodeIntelHub {
    #[must_use]
    pub fn new(max_roots: usize) -> Self {
        Self {
            max_roots,
            debounce: DEFAULT_DEBOUNCE,
            idle: IDLE_TIMEOUT,
            roots: Arc::default(),
        }
    }

    #[must_use]
    pub const fn with_debounce(mut self, debounce: Duration) -> Self {
        self.debounce = debounce;
        self
    }

    #[must_use]
    pub const fn with_idle(mut self, idle: Duration) -> Self {
        self.idle = idle;
        self
    }

    /// The root at `path`, started on first use. `max_files` applies only when this call starts
    /// it.
    pub fn root(&self, path: &Path, max_files: usize) -> Result<RootHandle, IntelError> {
        let root_error = |source| IntelError::Root {
            path: path.to_path_buf(),
            source,
        };
        let canonical = fs::canonicalize(path).map_err(root_error)?;
        if !canonical.is_dir() {
            return Err(root_error(io::Error::from(io::ErrorKind::NotADirectory)));
        }
        let mut roots = lock(&self.roots);
        roots.clock += 1;
        let now = roots.clock;
        if let Some(lease) = roots.leases.get_mut(&canonical) {
            lease.leased_at = now;
            lease.used_at = Instant::now();
            return Ok(RootHandle::new(Arc::clone(&lease.root)));
        }
        if roots.leases.len() >= self.max_roots {
            let idle = roots
                .leases
                .iter()
                .filter(|(_, lease)| Arc::strong_count(&lease.root) == 1)
                .min_by_key(|(_, lease)| lease.leased_at)
                .map(|(path, _)| path.clone())
                .ok_or(IntelError::TooManyRoots {
                    limit: self.max_roots,
                })?;
            roots.leases.remove(&idle);
        }
        let root = Arc::new(self.start(canonical.clone(), max_files)?);
        roots.leases.insert(
            canonical,
            Lease {
                root: Arc::clone(&root),
                leased_at: now,
                used_at: Instant::now(),
            },
        );
        if !roots.sweeping {
            roots.sweeping = self.spawn_sweeper();
        }
        Ok(RootHandle::new(root))
    }

    /// Stops keeping `path`, and every root under it, indexed. Each worker stops once the last
    /// handle to it is dropped. `path` may already be gone.
    pub fn forget(&self, path: &Path) -> bool {
        let canonical = fs::canonicalize(path)
            .ok()
            .or_else(|| {
                Some(
                    fs::canonicalize(path.parent()?)
                        .ok()?
                        .join(path.file_name()?),
                )
            })
            .unwrap_or_else(|| path.to_path_buf());
        let mut roots = lock(&self.roots);
        let held = roots.leases.len();
        roots.leases.retain(|root, _| !root.starts_with(&canonical));
        roots.leases.len() < held
    }

    /// Starts the thread that sweeps idle roots out, answering whether it runs.
    fn spawn_sweeper(&self) -> bool {
        let roots = Arc::downgrade(&self.roots);
        let idle = self.idle;
        thread::Builder::new()
            .name(SWEEP_THREAD_NAME.to_owned())
            .spawn(move || sweep_until_empty(&roots, idle))
            .inspect_err(|error| warn!(%error, "code intel could not start sweeping idle roots"))
            .is_ok()
    }

    fn start(&self, root: PathBuf, max_files: usize) -> Result<Root, IntelError> {
        let shared = Arc::new(Shared {
            root,
            status: ArcSwap::from_pointee(Status::default()),
            published: ArcSwapOption::empty(),
        });
        let (commands, receiver) = flume::unbounded();
        worker::spawn(Arc::clone(&shared), receiver, max_files, self.debounce)
            .map_err(IntelError::Spawn)?;
        Ok(Root { shared, commands })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::Arc,
        time::{Duration, Instant},
    };

    use arc_swap::{ArcSwap, ArcSwapOption};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{CodeIntelHub, Lease, Roots, lock};
    use crate::{model::Status, root::Root, worker::Shared};

    const IDLE: Duration = Duration::from_secs(600);
    const ROOT: &str = "/project";
    const MAX_FILES: usize = 100;

    fn roots(used_at: Instant) -> (Roots, Arc<Root>) {
        let root = Arc::new(Root {
            shared: Arc::new(Shared {
                root: PathBuf::from(ROOT),
                status: ArcSwap::from_pointee(Status::default()),
                published: ArcSwapOption::empty(),
            }),
            commands: flume::unbounded().0,
        });
        let mut roots = Roots::default();
        roots.leases.insert(
            PathBuf::from(ROOT),
            Lease {
                root: Arc::clone(&root),
                leased_at: 0,
                used_at,
            },
        );
        (roots, root)
    }

    #[test_case(true, IDLE * 2, true; "a_held_root_past_the_timeout_stays")]
    #[test_case(false, IDLE / 2, true; "an_unheld_root_inside_the_timeout_stays")]
    #[test_case(false, IDLE, false; "an_unheld_root_at_the_timeout_goes")]
    #[test_case(false, IDLE * 2, false; "an_unheld_root_past_the_timeout_goes")]
    fn sweep_drops_roots_idle_past_the_timeout(held: bool, elapsed: Duration, kept: bool) {
        let start = Instant::now();
        let (mut roots, root) = roots(start);
        if !held {
            drop(root);
        }

        roots.sweep(start + elapsed, IDLE);

        assert_eq!(roots.leases.contains_key(&PathBuf::from(ROOT)), kept);
    }

    #[test]
    fn a_root_released_after_a_sweep_saw_it_held_restarts_its_clock() {
        let start = Instant::now();
        let (mut roots, root) = roots(start);
        roots.sweep(start + IDLE * 2, IDLE);
        drop(root);

        roots.sweep(start + IDLE * 2 + IDLE / 2, IDLE);
        assert!(roots.leases.contains_key(&PathBuf::from(ROOT)));
        roots.sweep(start + IDLE * 3, IDLE);
        assert!(roots.leases.is_empty());
    }

    #[test]
    fn a_swept_root_is_dropped_and_a_sweeper_runs_while_roots_are_kept() {
        let directory = TempDir::new().unwrap();
        let hub = CodeIntelHub::new(1).with_idle(Duration::ZERO);
        let handle = hub.root(directory.path(), MAX_FILES).unwrap();
        let root = {
            let roots = lock(&hub.roots);
            assert!(roots.sweeping);
            Arc::downgrade(&roots.leases.values().next().unwrap().root)
        };
        drop(handle);

        lock(&hub.roots).sweep(Instant::now(), hub.idle);

        assert!(root.upgrade().is_none());
    }
}
