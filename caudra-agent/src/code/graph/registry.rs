//! The registry of open graphs: one engine session per graph file, process-wide.
//!
//! A graph is opened by its path, which the caller has authorised. Opening reads the file only
//! when its size, modification time or inode changed since, and a file whose bytes changed gets
//! a new resident under a new generation, so a handle to the old one is refused as
//! [`GraphError::Changed`]. The engine itself starts on the first call, which reserves its
//! memory cap against the registry's budget first: idle engines past the idle time go, then the
//! least recently used idle ones, and a call that still finds no room waits, within the
//! admission time and until cancelled, for a call in flight to end, else is refused as
//! [`GraphError::Busy`]. An engine with a call in flight is never evicted, and a graph has one
//! call in flight at a time, so concurrent calls on one graph share one load. A reaper task ends
//! idle engines without waiting for a call, and stops once its registry is dropped.
//!
//! No lock is held across I/O: a call takes its graph's session out of the registry, runs it,
//! and gives it back.

use std::collections::HashMap;
use std::fmt::Display;
use std::fs;
use std::future::Future;
use std::io;
use std::mem;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use caudra_files::fs::confined::MAX_GRAPH_BYTES;
use caudra_files::fs::read::{SaveError, replace_snapshot};
use caudra_graph::{Document, Instant as Moment, SIZE_CAP_BYTES, check_limits};
use futures_lite::FutureExt;
use smol::Timer;
use smol::channel::{self, Receiver, Sender};
use tracing::{info, warn};

use super::engine::{GraphEngine, LIMITS, MAX_ENGINES, memory_for};
#[cfg(debug_assertions)]
use super::protocol::Probe;
use super::protocol::{
    Answer, Identity, Judgement, Patch, Patched, Propose, Proposed, Read, Request, Review,
    Reviewed, Window,
};
use super::{GraphError, parse, patch, proposal, review, sha256};
use crate::engine::session::{Launch, Session, SessionLimits};
use crate::engine::{MEBIBYTE, frame};

/// The memory every resident engine may take together, counted by their caps. A graph at the
/// 20 MB size cap takes about 800 MiB, so two of the largest fit, or many small ones.
pub const BUDGET: u64 = 2048 * MEBIBYTE;
/// How long an engine stays loaded without a call.
pub const IDLE_TIME: Duration = Duration::from_secs(10 * 60);
/// How long a call waits for its graph's engine, or for room for it, before it is refused.
pub const ADMISSION_TIME: Duration = Duration::from_secs(30);
/// How long a load may take. An optimized build had a 20 MB graph ready in 1.6 s from spawn on
/// Linux (`adr/graph-documents.md` §10).
pub const LOAD_TIME: Duration = Duration::from_secs(60);
/// The CPU time an engine may spend, its load included, before the next call starts another.
pub const LIFETIME_CPU: Duration = Duration::from_secs(10 * 60);
/// How often a waiting call checks whether it was cancelled.
const WAIT_STEP: Duration = Duration::from_millis(50);
const GRAPH_FILE: &str = "the graph file";
const _: () = assert!(
    MAX_GRAPH_BYTES == SIZE_CAP_BYTES as u64,
    "a graph read from a commit must be held to the cap the engine opens"
);

static SHARED: LazyLock<Arc<Graphs>> = LazyLock::new(|| Graphs::new(Options::default()));

/// Answers true once the caller no longer wants the answer.
pub type Stop = Arc<dyn Fn() -> bool + Send + Sync>;

pub type Sleep<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// The time eviction reads and the reaper waits on, which tests set themselves.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    /// Resolves once this clock reaches `deadline`.
    fn sleep_until(&self, deadline: Instant) -> Sleep<'_>;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep_until(&self, deadline: Instant) -> Sleep<'_> {
        Box::pin(async move {
            Timer::at(deadline).await;
        })
    }
}

pub struct Options {
    pub launch: Launch,
    /// The memory caps of every resident engine together.
    pub budget: u64,
    pub max_resident: usize,
    pub idle: Duration,
    pub admission: Duration,
    /// Each read's deadline, a patch's update of the engine's included.
    pub request: Duration,
    pub clock: Arc<dyn Clock>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            launch: default_launch(),
            budget: BUDGET,
            max_resident: MAX_ENGINES,
            idle: IDLE_TIME,
            admission: ADMISSION_TIME,
            request: LIMITS.time,
            clock: Arc::new(SystemClock),
        }
    }
}

/// This binary's engine, or this process where [`crate::engine::in_process`] says so, as this
/// crate's own tests do.
fn default_launch() -> Launch {
    #[cfg(debug_assertions)]
    if crate::engine::in_process() {
        return Launch::InProcess;
    }
    Launch::Own
}

pub struct Graphs {
    options: Options,
    residents: Mutex<Residents>,
    /// Signalled whenever a call gives a session back or the reaper sweeps.
    returned: Condvar,
    /// Wakes the reaper to look again; dropping it ends the reaper.
    wake: Sender<()>,
}

#[derive(Default)]
struct Residents {
    graphs: HashMap<PathBuf, Resident>,
    /// The memory caps of the engines loaded or loading.
    reserved: u64,
    /// The engines loaded or loading.
    loaded: usize,
    /// The last generation given to a resident.
    generation: u64,
}

struct Resident {
    generation: u64,
    identity: Identity,
    /// How the file looked when its bytes were last hashed; none forces the next open to hash it.
    fingerprint: Option<Fingerprint>,
    /// The memory cap its next engine gets, from the file's size.
    memory: u64,
    /// The session, unless a call holds it.
    session: Option<Session<GraphEngine>>,
    /// The memory its loaded engine holds in the budget; zero when none is loaded.
    reserved: u64,
    used: Instant,
}

#[derive(Debug, PartialEq, Eq)]
struct Fingerprint {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    inode: u64,
}

/// A session a call took out of the registry, with what it needs to load.
struct Checkout {
    path: PathBuf,
    generation: u64,
    identity: Identity,
    memory: u64,
    session: Session<GraphEngine>,
    /// The memory the call holds in the budget.
    reserved: u64,
}

/// What a write left: the file's SHA-256, the warnings it added, and what the change reports.
struct Wrote<T> {
    sha256: String,
    warnings: Vec<String>,
    report: T,
}

/// An open graph file. Calls on it go to the registry's engine for the file as this handle
/// opened it.
#[derive(Clone)]
pub struct Graph {
    graphs: Arc<Graphs>,
    path: PathBuf,
    generation: u64,
    sha256: String,
}

impl Graphs {
    /// The registry this process shares.
    pub fn shared() -> Arc<Self> {
        Arc::clone(&SHARED)
    }

    pub fn new(options: Options) -> Arc<Self> {
        let (wake, wakes) = channel::bounded(1);
        let clock = Arc::clone(&options.clock);
        let graphs = Arc::new(Self {
            options,
            residents: Mutex::new(Residents::default()),
            returned: Condvar::new(),
            wake,
        });
        smol::spawn(reap(Arc::downgrade(&graphs), clock, wakes)).detach();
        graphs
    }

    /// The graph file at `path`, reloaded when its bytes changed since it was last opened.
    pub async fn open(self: &Arc<Self>, path: impl Into<PathBuf>) -> Result<Graph, GraphError> {
        let graphs = Arc::clone(self);
        let path = path.into();
        smol::unblock(move || graphs.open_now(&path)).await
    }

    /// Ends every engine idle past the idle time, and answers when the next loaded one will be.
    fn sweep(&self) -> Option<Instant> {
        let now = self.options.clock.now();
        let next = self.lock().sweep(now, self.options.idle);
        self.returned.notify_all();
        next
    }

    /// Whether the engine for the graph at `path` ended within `time`.
    #[cfg(test)]
    pub(super) fn ended_within(&self, path: &Path, time: Duration) -> bool {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let deadline = Instant::now() + time;
        let mut residents = self.lock();
        loop {
            let loaded = residents
                .graphs
                .get(&path)
                .is_some_and(|resident| resident.reserved > 0);
            let left = deadline.saturating_duration_since(Instant::now());
            if !loaded || left.is_zero() {
                return !loaded;
            }
            residents = self
                .returned
                .wait_timeout(residents, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Whether an engine for the graph at `path` is loaded and idle.
    pub fn is_loaded(&self, path: &Path) -> bool {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        self.lock()
            .graphs
            .get(&path)
            .is_some_and(|resident| resident.reserved > 0)
    }

    fn open_now(self: &Arc<Self>, path: &Path) -> Result<Graph, GraphError> {
        let path = fs::canonicalize(path).map_err(|error| io_error(path, &error))?;
        let fingerprint = fingerprint(&path).ok();
        let graph = |generation, identity: &Identity| Graph {
            graphs: Arc::clone(self),
            path: path.clone(),
            generation,
            sha256: identity.sha256.clone(),
        };
        if let Some(resident) = self.lock().graphs.get(&path)
            && fingerprint.is_some()
            && resident.fingerprint == fingerprint
        {
            return Ok(graph(resident.generation, &resident.identity));
        }
        let bytes = read(&path)?;
        let identity = identify(&bytes);
        let memory = memory_for(bytes.len() as u64);
        drop(bytes);
        let now = self.options.clock.now();
        let mut residents = self.lock();
        if let Some(resident) = residents.graphs.get_mut(&path)
            && resident.identity == identity
        {
            resident.fingerprint = fingerprint;
            return Ok(graph(resident.generation, &resident.identity));
        }
        if residents.graphs.contains_key(&path) {
            info!(path = %path.display(), sha256 = %identity.sha256, "the graph file changed, so its engine loads it again");
            residents.evict(&path);
        }
        residents.generation += 1;
        let generation = residents.generation;
        residents.graphs.insert(
            path.clone(),
            Resident {
                generation,
                identity: identity.clone(),
                fingerprint,
                memory,
                session: Some(self.session(memory)),
                reserved: 0,
                used: now,
            },
        );
        Ok(graph(generation, &identity))
    }

    fn session(&self, memory: u64) -> Session<GraphEngine> {
        Session::new(
            self.options.launch.clone(),
            SessionLimits {
                load: LOAD_TIME,
                memory,
                lifetime_cpu: LIFETIME_CPU,
            },
        )
    }

    fn lock(&self) -> MutexGuard<'_, Residents> {
        self.residents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers `request`, with `parts`, on `graph`'s engine within `time`, loading it first when
    /// none is.
    fn call(
        &self,
        graph: &Graph,
        request: Request,
        parts: Vec<Vec<u8>>,
        time: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<Answer, GraphError> {
        let mut checkout = self.checkout(graph, true, stop)?;
        let answered = self.run(&mut checkout, request, parts, time, stop);
        self.give_back(checkout);
        answered
    }

    /// Takes `graph`'s session out of the registry once no other call holds it, reserving room
    /// for its engine first when `admit` asks and none is loaded.
    fn checkout(
        &self,
        graph: &Graph,
        admit: bool,
        stop: &dyn Fn() -> bool,
    ) -> Result<Checkout, GraphError> {
        let deadline = Instant::now() + self.options.admission;
        let mut residents = self.lock();
        loop {
            residents.sweep(self.options.clock.now(), self.options.idle);
            if let Some(checkout) = residents.take(graph, admit, &self.options)? {
                return Ok(checkout);
            }
            if stop() {
                return Err(GraphError::Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(GraphError::Busy);
            }
            residents = self
                .returned
                .wait_timeout(residents, left.min(WAIT_STEP))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Runs `request` on the checked-out session, starting a new one sized for the file when
    /// none is loaded.
    fn run(
        &self,
        checkout: &mut Checkout,
        request: Request,
        parts: Vec<Vec<u8>>,
        time: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<Answer, GraphError> {
        if !checkout.session.loaded() {
            checkout.session = self.session(checkout.memory);
        }
        let Checkout {
            path,
            identity,
            session,
            ..
        } = checkout;
        let load = || Ok((identity.clone(), vec![read(path)?]));
        session
            .call(load, request, parts, time, stop)
            .map(|(answer, _)| answer)
    }

    fn give_back(&self, checkout: Checkout) {
        let Checkout {
            path,
            generation,
            mut session,
            reserved,
            ..
        } = checkout;
        let now = self.options.clock.now();
        let mut residents = self.lock();
        let loaded = session.loaded();
        let kept = match residents.current(&path, generation) {
            Some(resident) => {
                resident.used = now;
                resident.reserved = if loaded { reserved } else { 0 };
                resident.session = Some(session);
                loaded
            }
            None => {
                session.retire();
                false
            }
        };
        if !kept {
            residents.release(reserved);
        }
        drop(residents);
        self.returned.notify_all();
        let _ = self.wake.try_send(());
    }

    /// Writes what `change` makes of the file, then moves the engine to it when one is loaded:
    /// an engine that does not confirm the move is ended, so the next call loads the file as
    /// written.
    fn change<T>(
        &self,
        graph: &Graph,
        base: Option<&str>,
        change: impl FnOnce(&Document, Moment) -> Result<(Document, T), GraphError>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Wrote<T>, GraphError> {
        let mut checkout = self.checkout(graph, false, stop)?;
        let wrote = self.write(&mut checkout, base, change, stop);
        self.give_back(checkout);
        wrote
    }

    /// Changes the file only while it still hashes to `base`, the version the change was made
    /// against, when one is given, and only to a document that validates no worse.
    fn write<T>(
        &self,
        checkout: &mut Checkout,
        base: Option<&str>,
        change: impl FnOnce(&Document, Moment) -> Result<(Document, T), GraphError>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Wrote<T>, GraphError> {
        let bytes = read(&checkout.path)?;
        let current = sha256(&bytes);
        if let Some(base) = base
            && current != base
        {
            return Err(stale_base(base, current));
        }
        let document = parse(&bytes)?;
        let now = Moment::now();
        let (changed, report) = change(&document, now)?;
        let warnings = patch::check(&document, &changed, now)?;
        let next = changed.to_canonical();
        check_limits(next.len(), changed.records().len())
            .map_err(|error| GraphError::Invalid(vec![error.to_string()]))?;
        drop((document, changed));
        let sha256 = super::sha256(&next);
        if sha256 != current {
            self.replace(&checkout.path, &next, &bytes, stop)
                .map_err(|error| match error {
                    SaveError::Stale(_) => match read(&checkout.path) {
                        Ok(now) => stale_base(base.unwrap_or(&current), super::sha256(&now)),
                        Err(error) => error,
                    },
                    SaveError::Stopped(_) => GraphError::Cancelled,
                    error => io_error(&checkout.path, &error),
                })?;
            checkout.identity.sha256 = sha256.clone();
            checkout.memory = memory_for(next.len() as u64);
            self.wrote(checkout);
            if checkout.session.loaded() {
                let request = Request::ApplyPatch {
                    base: current,
                    next: sha256.clone(),
                };
                let time = self.options.request;
                match self.run(checkout, request, vec![next], time, stop) {
                    Ok(Answer::Patched { sha256: moved }) if moved == sha256 => {}
                    answered => {
                        warn!(path = %checkout.path.display(), ?answered, "the graph engine did not take the patch, so it loads the file again");
                        checkout.session.retire();
                    }
                }
            }
        }
        Ok(Wrote {
            sha256,
            warnings,
            report,
        })
    }

    /// Writes `next` over the file at `path` only while it still holds `current`, the bytes the
    /// patch was checked against. The file stays locked from that last comparison through the
    /// rename, so a patch from another process cannot land in between. While another writer holds
    /// the lock, this one waits for it within the admission time, and then finds the file changed.
    fn replace(
        &self,
        path: &Path,
        next: &[u8],
        current: &[u8],
        stop: &dyn Fn() -> bool,
    ) -> Result<(), SaveError> {
        let deadline = Instant::now() + self.options.admission;
        loop {
            match replace_snapshot(path, next, current, MAX_GRAPH_BYTES, None, stop) {
                Err(error) if locked(&error) && Instant::now() < deadline && !stop() => {
                    thread::sleep(WAIT_STEP);
                }
                saved => return saved.map(drop),
            }
        }
    }

    /// Records the file `checkout` wrote as its graph's current one.
    fn wrote(&self, checkout: &Checkout) {
        let fingerprint = fingerprint(&checkout.path).ok();
        if let Some(resident) = self.lock().current(&checkout.path, checkout.generation) {
            resident.identity = checkout.identity.clone();
            resident.fingerprint = fingerprint;
            resident.memory = checkout.memory;
        }
    }
}

impl Residents {
    fn current(&mut self, path: &Path, generation: u64) -> Option<&mut Resident> {
        self.graphs
            .get_mut(path)
            .filter(|resident| resident.generation == generation)
    }

    /// `graph`'s session, unless a call holds it or `admit` finds no room for its engine.
    fn take(
        &mut self,
        graph: &Graph,
        admit: bool,
        options: &Options,
    ) -> Result<Option<Checkout>, GraphError> {
        let resident = self
            .current(&graph.path, graph.generation)
            .ok_or(GraphError::Changed)?;
        if resident.session.is_none() {
            return Ok(None);
        }
        let (memory, held) = (resident.memory, resident.reserved);
        let reserved = match held > 0 || !admit {
            true => held,
            false if self.admit(&graph.path, memory, options) => memory,
            false => return Ok(None),
        };
        // Admission evicts only other graphs' engines, so this graph and its session stay.
        let Some(resident) = self.current(&graph.path, graph.generation) else {
            return Err(GraphError::Changed);
        };
        let Some(session) = resident.session.take() else {
            return Ok(None);
        };
        resident.reserved = 0;
        Ok(Some(Checkout {
            path: graph.path.clone(),
            generation: graph.generation,
            identity: resident.identity.clone(),
            memory: resident.memory,
            session,
            reserved,
        }))
    }

    /// Reserves `memory` for the engine of `path`, evicting the least recently used idle
    /// engines of other graphs until it fits. A lone engine always fits.
    fn admit(&mut self, path: &Path, memory: u64, options: &Options) -> bool {
        loop {
            let fits = self.reserved.saturating_add(memory) <= options.budget
                && self.loaded < options.max_resident;
            if fits || self.loaded == 0 {
                self.reserved = self.reserved.saturating_add(memory);
                self.loaded += 1;
                return true;
            }
            let victim = self
                .graphs
                .iter()
                .filter(|(other, resident)| {
                    other.as_path() != path && resident.session.is_some() && resident.reserved > 0
                })
                .min_by_key(|(_, resident)| resident.used)
                .map(|(other, _)| other.clone());
            match victim {
                Some(victim) => {
                    info!(path = %victim.display(), "a graph engine is evicted to make room for another");
                    self.evict(&victim);
                }
                None => return false,
            }
        }
    }

    /// Ends the idle engine of `path`, if one is loaded.
    fn evict(&mut self, path: &Path) {
        let Some(resident) = self.graphs.get_mut(path) else {
            return;
        };
        let reserved = mem::take(&mut resident.reserved);
        if let Some(session) = resident.session.as_mut() {
            session.retire();
        }
        if reserved > 0 {
            self.release(reserved);
        }
    }

    /// Ends every engine idle since `now - idle`, and answers when the next loaded one will be.
    fn sweep(&mut self, now: Instant, idle: Duration) -> Option<Instant> {
        let idles = |resident: &Resident| {
            (resident.session.is_some() && resident.reserved > 0)
                .then_some(resident.used)
                .and_then(|used| used.checked_add(idle))
        };
        let idled: Vec<PathBuf> = self
            .graphs
            .iter()
            .filter(|(_, resident)| idles(resident).is_some_and(|at| at <= now))
            .map(|(path, _)| path.clone())
            .collect();
        for path in idled {
            info!(path = %path.display(), "an idle graph engine is ended");
            self.evict(&path);
        }
        self.graphs.values().filter_map(idles).min()
    }

    fn release(&mut self, reserved: u64) {
        if reserved > 0 {
            self.reserved = self.reserved.saturating_sub(reserved);
            self.loaded = self.loaded.saturating_sub(1);
        }
    }
}

impl Graph {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The SHA-256 of the file as this handle opened it.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub async fn read(&self, read: Read, stop: Stop) -> Result<Answer, GraphError> {
        let graph = self.clone();
        smol::unblock(move || {
            let time = graph.graphs.options.request;
            let request = Request::Read(read);
            graph.graphs.call(&graph, request, Vec::new(), time, &*stop)
        })
        .await
    }

    /// What changed to this graph from `old`, an older revision of it, read from its file as that
    /// handle opened it, else refused as [`GraphError::Changed`].
    pub async fn diff(
        &self,
        old: &Graph,
        window: Window,
        stop: Stop,
    ) -> Result<Answer, GraphError> {
        let graph = self.clone();
        let old = old.clone();
        smol::unblock(move || {
            let bytes = read(&old.path)?;
            let time = graph.graphs.options.request;
            let request = Request::Diff {
                old: old.sha256,
                window,
            };
            graph
                .graphs
                .call(&graph, request, vec![bytes], time, &*stop)
        })
        .await
    }

    /// Validates `patch` against the file, writes it, and brings the engine to it.
    pub async fn patch(&self, patch: Patch, stop: Stop) -> Result<Patched, GraphError> {
        let graph = self.clone();
        smol::unblock(move || {
            let Patch { base, ops, writer } = patch;
            let apply = |document: &Document, now: Moment| {
                let applied = patch::apply(document, &ops, &writer, &now.to_string())?;
                Ok((applied.document, (applied.written, applied.removed)))
            };
            let wrote = graph.graphs.change(&graph, Some(&base), apply, &*stop)?;
            let (written, removed) = wrote.report;
            Ok(Patched {
                sha256: wrote.sha256,
                written,
                removed,
                warnings: wrote.warnings,
            })
        })
        .await
    }

    /// Checks `propose` against the file, then writes its records as proposed, each with an
    /// entry in the review queue.
    pub async fn propose(&self, propose: Propose, stop: Stop) -> Result<Proposed, GraphError> {
        let graph = self.clone();
        smol::unblock(move || {
            let apply = |document: &Document, now: Moment| proposal::apply(document, &propose, now);
            let wrote = graph
                .graphs
                .change(&graph, Some(&propose.base), apply, &*stop)?;
            Ok(Proposed {
                sha256: wrote.sha256,
                written: wrote.report.written,
                queued: wrote.report.queued,
                unchanged: wrote.report.unchanged,
                warnings: wrote.warnings,
            })
        })
        .await
    }

    /// Writes a review for each decision of `request`, each giving its target a new status.
    pub async fn review(&self, request: Review, stop: Stop) -> Result<Reviewed, GraphError> {
        let graph = self.clone();
        smol::unblock(move || {
            let apply = |document: &Document, now: Moment| review::decide(document, &request, now);
            let wrote = graph
                .graphs
                .change(&graph, Some(&request.base), apply, &*stop)?;
            Ok(Reviewed {
                sha256: wrote.sha256,
                written: wrote.report.written,
                unchanged: wrote.report.unchanged,
                warnings: wrote.warnings,
            })
        })
        .await
    }

    /// Keeps each judgement in a review of its target, written by `writer`, onto the file as it
    /// is now. A target no longer proposed, or judged already, is left as it is.
    pub async fn suggest(
        &self,
        judged: Vec<(String, Judgement)>,
        writer: String,
        stop: Stop,
    ) -> Result<Reviewed, GraphError> {
        let graph = self.clone();
        smol::unblock(move || {
            let apply =
                |document: &Document, now: Moment| review::suggest(document, &judged, &writer, now);
            let wrote = graph.graphs.change(&graph, None, apply, &*stop)?;
            Ok(Reviewed {
                sha256: wrote.sha256,
                written: wrote.report.written,
                unchanged: wrote.report.unchanged,
                warnings: wrote.warnings,
            })
        })
        .await
    }

    /// Sends a test probe within `time`. Debug builds only.
    #[cfg(debug_assertions)]
    pub async fn probe(&self, probe: Probe, time: Duration) -> Result<Answer, GraphError> {
        let graph = self.clone();
        smol::unblock(move || {
            graph
                .graphs
                .call(&graph, Request::Probe(probe), Vec::new(), time, &|| false)
        })
        .await
    }
}

/// Ends engines as they idle out, waking when the next one will or when a call gives a session
/// back, until the registry is dropped.
async fn reap(graphs: Weak<Graphs>, clock: Arc<dyn Clock>, wakes: Receiver<()>) {
    while let Some(next) = graphs.upgrade().map(|graphs| graphs.sweep()) {
        let woken = async {
            let _ = wakes.recv().await;
        };
        match next {
            Some(deadline) => clock.sleep_until(deadline).or(woken).await,
            None => woken.await,
        }
    }
}

fn identify(bytes: &[u8]) -> Identity {
    Identity {
        sha256: sha256(bytes),
        stamp: frame::stamp().to_owned(),
        embedding: None,
    }
}

/// The file at `path`, refused past the size cap before it is read.
fn read(path: &Path) -> Result<Vec<u8>, GraphError> {
    let size = fs::metadata(path)
        .map_err(|error| io_error(path, &error))?
        .len();
    if size > SIZE_CAP_BYTES as u64 {
        return Err(GraphError::TooLarge {
            what: GRAPH_FILE.to_owned(),
            size,
            limit: SIZE_CAP_BYTES as u64,
        });
    }
    fs::read(path).map_err(|error| io_error(path, &error))
}

fn fingerprint(path: &Path) -> io::Result<Fingerprint> {
    let metadata = fs::metadata(path)?;
    Ok(Fingerprint {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        #[cfg(unix)]
        inode: metadata.ino(),
    })
}

/// Whether a save failed only because another writer holds the file's lock. Only Unix saves lock.
fn locked(error: &SaveError) -> bool {
    #[cfg(unix)]
    return matches!(error, SaveError::Busy(_));
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

fn stale_base(base: &str, current: String) -> GraphError {
    GraphError::StaleBase {
        base: base.to_owned(),
        current,
    }
}

fn io_error(path: &Path, error: &dyn Display) -> GraphError {
    GraphError::Io {
        path: path.display().to_string(),
        reason: error.to_string(),
    }
}
