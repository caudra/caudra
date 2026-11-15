use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};

use arc_swap::{ArcSwap, ArcSwapOption};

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

static HUB: LazyLock<CodeIntelHub> = LazyLock::new(|| CodeIntelHub::new(MAX_ROOTS));

/// The hub every surface of this process shares.
pub fn hub() -> &'static CodeIntelHub {
    &HUB
}

/// Indexed roots, each kept until [`CodeIntelHub::forget`], or until a new root needs its place
/// while no handle to it is held.
pub struct CodeIntelHub {
    max_roots: usize,
    debounce: Duration,
    roots: Mutex<Roots>,
}

#[derive(Default)]
struct Roots {
    leases: HashMap<PathBuf, Lease>,
    clock: u64,
}

struct Lease {
    root: Arc<Root>,
    leased_at: u64,
}

impl CodeIntelHub {
    #[must_use]
    pub fn new(max_roots: usize) -> Self {
        Self {
            max_roots,
            debounce: DEFAULT_DEBOUNCE,
            roots: Mutex::default(),
        }
    }

    #[must_use]
    pub const fn with_debounce(mut self, debounce: Duration) -> Self {
        self.debounce = debounce;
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
        let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        roots.clock += 1;
        let now = roots.clock;
        if let Some(lease) = roots.leases.get_mut(&canonical) {
            lease.leased_at = now;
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
            },
        );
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
        let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        let held = roots.leases.len();
        roots.leases.retain(|root, _| !root.starts_with(&canonical));
        roots.leases.len() < held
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
