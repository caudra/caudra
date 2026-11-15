//! The thread that owns one root's index. It applies disk changes and overlays in the order they
//! arrive, builds snapshots on a thread of its own, and tells subscribers what changed.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_files::fs::watch::{Reach, Watch};
use flume::{Receiver, Selector, Sender, TrySendError};
use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use workcell_code_intel::{
    Diagnostic, FileView, Index, IndexError, OverlayOwner, PositionEncoding, Snapshot, Upsert,
    query,
};
use workcell_mcp_files::{FileToolGroup, FilesystemLimits};
use workcell_mcp_source_code_graph::{
    CrawlSkip, Crawled, SourceCodeGraphLimits, crawl, crawl_filesystem_limits, read_confined,
};
use workcell_source_code_graph::{IngestLimits, Language, SkipReason, SourceInput};

use crate::{
    model::{Ack, DiagnosticsState, Event, IndexState, Scope, ScopedReport, Sequenced, Status},
    paths::relative_to,
};

const WORKER_THREAD_NAME: &str = "code-intel";
const RUNTIME_THREAD_NAME: &str = "code-intel-io";
const BUILD_THREAD_NAME: &str = "code-intel-build";
const RUNTIME_WORKERS: usize = 1;
/// Files extracted between two looks at the command queue during a crawl.
const CRAWL_BATCH: usize = 128;
/// How often the watch is drained when nothing else wakes the worker.
const WATCH_POLL: Duration = Duration::from_millis(100);

/// What the worker publishes for callers to read without asking it.
pub(crate) struct Shared {
    pub(crate) root: PathBuf,
    pub(crate) status: ArcSwap<Status>,
    pub(crate) published: ArcSwapOption<Snapshot>,
}

pub(crate) struct SnapshotReply {
    /// The last snapshot of the asker's view, else of disk.
    pub(crate) last: Option<Arc<Snapshot>>,
    /// Set when `last` predates a change; answers once a snapshot that covers it is built.
    pub(crate) fresh: Option<Receiver<Arc<Snapshot>>>,
}

pub(crate) enum Command {
    Refresh {
        paths: Vec<String>,
        reply: Sender<u64>,
    },
    File {
        path: String,
        owner: Option<OverlayOwner>,
        reply: Sender<Option<FileView>>,
    },
    Open {
        owner: OverlayOwner,
        path: String,
        text: String,
        revision: u64,
        reply: Sender<Result<Ack, IndexError>>,
    },
    Change {
        owner: OverlayOwner,
        path: String,
        text: String,
        revision: u64,
        reply: Sender<Result<Ack, IndexError>>,
    },
    Close {
        owner: OverlayOwner,
        path: String,
        reply: Sender<bool>,
    },
    CloseOwner {
        owner: OverlayOwner,
    },
    Snapshot {
        owner: Option<OverlayOwner>,
        wait: bool,
        reply: Sender<SnapshotReply>,
    },
    Subscribe {
        owner: Option<OverlayOwner>,
        encoding: PositionEncoding,
        sender: Sender<Sequenced>,
    },
    Diagnostics {
        owner: Option<OverlayOwner>,
        encoding: PositionEncoding,
        reply: Sender<DiagnosticsState>,
    },
}

enum Internal {
    Crawled(Result<Crawled, String>),
    Built {
        requested: Option<OverlayOwner>,
        snapshot: Arc<Snapshot>,
    },
}

enum Message {
    Command(Command),
    Internal(Internal),
    Stop,
}

enum Disk {
    Text(String),
    Skip(SkipReason),
    Gone,
    Ignore,
}

struct Waiter {
    /// The index generation when the query arrived.
    wanted: u64,
    /// `None` for a caller that answered from the last snapshot and only wants a rebuild.
    reply: Option<Sender<Arc<Snapshot>>>,
}

struct Subscriber {
    owner: Option<OverlayOwner>,
    encoding: PositionEncoding,
    sender: Sender<Sequenced>,
    lagged: bool,
}

impl Subscriber {
    fn hears(&self, scope: &Scope) -> bool {
        scope
            .owner()
            .is_none_or(|owner| self.owner.as_ref() == Some(owner))
    }

    /// Returns whether the subscriber is still there.
    fn deliver(&mut self, sequenced: Sequenced) -> bool {
        if self.lagged {
            let resync = Sequenced {
                seq: sequenced.seq,
                event: Event::Resync,
            };
            match self.sender.try_send(resync) {
                Ok(()) => self.lagged = false,
                Err(TrySendError::Full(_)) => return true,
                Err(TrySendError::Disconnected(_)) => return false,
            }
        }
        match self.sender.try_send(sequenced) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.lagged = true;
                true
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

/// One crawl, from its start to its last extracted batch.
struct Crawl {
    /// `None` until the listing and reads come back.
    listed: Option<HashSet<String>>,
    pending: VecDeque<SourceInput>,
    /// Paths read from disk since the crawl started, which its older reads must not overwrite.
    fresher: HashSet<String>,
    truncated: bool,
    started: Instant,
}

impl Crawl {
    fn new() -> Self {
        Self {
            listed: None,
            pending: VecDeque::new(),
            fresher: HashSet::new(),
            truncated: false,
            started: Instant::now(),
        }
    }
}

pub(crate) struct Worker {
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    internal: Receiver<Internal>,
    internal_sender: Sender<Internal>,
    runtime: Option<Runtime>,
    files: Option<Arc<FileToolGroup>>,
    limits: SourceCodeGraphLimits,
    debounce: Duration,
    index: Index,
    watch: Option<Watch>,
    state: IndexState,
    failure: Option<String>,
    crawl: Option<Crawl>,
    crawl_truncated: bool,
    disk_changed_at: Option<Instant>,
    building: bool,
    waiters: HashMap<Option<OverlayOwner>, Vec<Waiter>>,
    /// Diagnostics subscribers were last told, in UTF-8 positions. Disk files appear only while
    /// they have some; open overlays appear even when clean.
    reported: HashMap<(Scope, String), Vec<Diagnostic>>,
    subscribers: Vec<Subscriber>,
    seq: u64,
    token: CancellationToken,
}

pub(crate) fn spawn(
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    max_files: usize,
    debounce: Duration,
) -> io::Result<()> {
    thread::Builder::new()
        .name(WORKER_THREAD_NAME.to_owned())
        .spawn(move || Worker::start(shared, commands, max_files, debounce).run())
        .map(drop)
}

fn limits(max_files: usize) -> SourceCodeGraphLimits {
    let defaults = SourceCodeGraphLimits::default();
    SourceCodeGraphLimits {
        max_files,
        ingest: IngestLimits {
            max_files,
            ..defaults.ingest
        },
        ..defaults
    }
}

/// The listing must see every file, not only `max_files` of them, so the crawl's own cap counts
/// source files and the rest of the tree does not crowd them out.
fn filesystem_limits(limits: &SourceCodeGraphLimits) -> FilesystemLimits {
    FilesystemLimits {
        max_search_results: limits.max_traversal_entries,
        ..crawl_filesystem_limits(limits)
    }
}

fn open_files(
    root: &Path,
    limits: &SourceCodeGraphLimits,
) -> Result<(Runtime, Arc<FileToolGroup>), String> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKERS)
        .thread_name(RUNTIME_THREAD_NAME)
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let files = runtime
        .block_on(FileToolGroup::new(
            root,
            false,
            Some(filesystem_limits(limits)),
        ))
        .map_err(|error| error.to_string())?;
    Ok((runtime, Arc::new(files)))
}

const fn skip_reason(skip: CrawlSkip) -> Option<SkipReason> {
    match skip {
        CrawlSkip::Oversize => Some(SkipReason::Oversize),
        CrawlSkip::NotText => Some(SkipReason::Encoding),
        CrawlSkip::UnknownLanguage | CrawlSkip::Unreadable => None,
    }
}

impl Worker {
    fn start(
        shared: Arc<Shared>,
        commands: Receiver<Command>,
        max_files: usize,
        debounce: Duration,
    ) -> Self {
        let limits = limits(max_files);
        let (internal_sender, internal) = flume::unbounded();
        let mut worker = Self {
            commands,
            internal,
            internal_sender,
            runtime: None,
            files: None,
            limits,
            debounce,
            index: Index::new(limits.ingest),
            watch: None,
            state: IndexState::Indexing,
            failure: None,
            crawl: None,
            crawl_truncated: false,
            disk_changed_at: None,
            building: false,
            waiters: HashMap::new(),
            reported: HashMap::new(),
            subscribers: Vec::new(),
            seq: 0,
            token: CancellationToken::new(),
            shared,
        };
        match open_files(&worker.shared.root, &worker.limits) {
            Ok((runtime, files)) => {
                worker.runtime = Some(runtime);
                worker.files = Some(files);
                worker.watch = Watch::start_with_ignored(&worker.shared.root, false, Reach::Tree);
                worker.start_crawl();
            }
            Err(failure) => {
                warn!(root = %worker.shared.root.display(), %failure, "code intel could not open the root");
                worker.state = IndexState::Failed;
                worker.failure = Some(failure);
            }
        }
        worker
    }

    fn run(mut self) {
        loop {
            match self.next_message() {
                Some(Message::Command(command)) => self.handle(command),
                Some(Message::Internal(internal)) => self.absorb(internal),
                Some(Message::Stop) => break,
                None => {}
            }
            self.drain_watch();
            self.index_batch();
            self.schedule_build();
            self.update_status();
        }
        self.token.cancel();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }

    fn next_message(&self) -> Option<Message> {
        Selector::new()
            .recv(&self.commands, |command| {
                command.map_or(Message::Stop, Message::Command)
            })
            .recv(&self.internal, |internal| {
                internal.map_or(Message::Stop, Message::Internal)
            })
            .wait_timeout(self.wake_after())
            .ok()
    }

    fn wake_after(&self) -> Duration {
        if self
            .crawl
            .as_ref()
            .is_some_and(|crawl| crawl.listed.is_some())
        {
            return Duration::ZERO;
        }
        self.disk_changed_at
            .map_or(WATCH_POLL, |since| {
                self.debounce.saturating_sub(since.elapsed())
            })
            .min(WATCH_POLL)
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Refresh { paths, reply } => {
                self.apply_disk(paths);
                let _ = reply.send(self.index.generation());
            }
            Command::File { path, owner, reply } => {
                let _ = reply.send(self.index.file(&path, owner.as_ref()));
            }
            Command::Open {
                owner,
                path,
                text,
                revision,
                reply,
            } => {
                let applied = self.index.open(&owner, &path, &text, revision);
                let _ = reply.send(self.overlay_applied(applied, owner, &path, revision));
            }
            Command::Change {
                owner,
                path,
                text,
                revision,
                reply,
            } => {
                let applied = self.index.change(&owner, &path, &text, revision);
                let _ = reply.send(self.overlay_applied(applied, owner, &path, revision));
            }
            Command::Close { owner, path, reply } => {
                let closed = self.index.close(&owner, &path);
                if closed {
                    self.clear(Scope::Overlay(owner), path);
                }
                let _ = reply.send(closed);
            }
            Command::CloseOwner { owner } => {
                self.index.close_owner(&owner);
                let scope = Scope::Overlay(owner);
                let paths: Vec<String> = self
                    .reported
                    .keys()
                    .filter(|(reported, _)| *reported == scope)
                    .map(|(_, path)| path.clone())
                    .collect();
                for path in paths {
                    self.clear(scope.clone(), path);
                }
            }
            Command::Snapshot { owner, wait, reply } => {
                let _ = reply.send(self.snapshot(owner.as_ref(), wait));
            }
            Command::Subscribe {
                owner,
                encoding,
                sender,
            } => {
                let mut subscriber = Subscriber {
                    owner,
                    encoding,
                    sender,
                    lagged: false,
                };
                let status = Sequenced {
                    seq: self.seq,
                    event: Event::Status((**self.shared.status.load()).clone()),
                };
                if subscriber.deliver(status) {
                    self.subscribers.push(subscriber);
                }
            }
            Command::Diagnostics {
                owner,
                encoding,
                reply,
            } => {
                let _ = reply.send(self.diagnostics_state(owner.as_ref(), encoding));
            }
        }
    }

    fn absorb(&mut self, internal: Internal) {
        match internal {
            Internal::Crawled(crawled) => self.crawled(crawled),
            Internal::Built {
                requested,
                snapshot,
            } => {
                self.building = false;
                self.index.adopt(Arc::clone(&snapshot));
                let newer = self
                    .shared
                    .published
                    .load()
                    .as_ref()
                    .is_none_or(|published| published.generation() < snapshot.generation());
                if snapshot.owner().is_none() && newer {
                    self.shared.published.store(Some(Arc::clone(&snapshot)));
                }
                if let Some(waiters) = self.waiters.get_mut(&requested) {
                    waiters.retain(|waiter| {
                        if snapshot.generation() < waiter.wanted {
                            return true;
                        }
                        if let Some(reply) = &waiter.reply {
                            let _ = reply.send(Arc::clone(&snapshot));
                        }
                        false
                    });
                }
            }
        }
    }

    fn overlay_applied(
        &mut self,
        applied: Result<(), IndexError>,
        owner: OverlayOwner,
        path: &str,
        revision: u64,
    ) -> Result<Ack, IndexError> {
        applied?;
        self.report(Scope::Overlay(owner), path);
        Ok(Ack {
            revision,
            generation: self.index.generation(),
        })
    }

    fn snapshot(&mut self, owner: Option<&OverlayOwner>, wait: bool) -> SnapshotReply {
        let view = self.index.view_owner(owner);
        let last = self.index.last_snapshot(view.as_ref());
        let current = self.state == IndexState::Ready
            && last
                .as_ref()
                .is_some_and(|snapshot| self.index.is_current(snapshot, view.as_ref()));
        if current {
            return SnapshotReply { last, fresh: None };
        }
        let (reply, fresh) = flume::bounded(1);
        self.waiters.entry(view).or_default().push(Waiter {
            wanted: self.index.generation(),
            reply: wait.then_some(reply),
        });
        SnapshotReply {
            last,
            fresh: Some(fresh),
        }
    }

    fn start_crawl(&mut self) {
        let (Some(runtime), Some(files)) = (&self.runtime, &self.files) else {
            return;
        };
        let files = Arc::clone(files);
        let limits = self.limits;
        let sender = self.internal_sender.clone();
        let token = self.token.clone();
        runtime.spawn(async move {
            let crawled = crawl(&files, None, &limits, None, &token)
                .await
                .map_err(|error| error.to_string());
            let _ = sender.send(Internal::Crawled(crawled));
        });
        self.crawl = Some(Crawl::new());
    }

    fn crawled(&mut self, crawled: Result<Crawled, String>) {
        let Some(mut crawl) = self.crawl.take() else {
            return;
        };
        let crawled = match crawled {
            Ok(crawled) => crawled,
            Err(failure) => {
                warn!(root = %self.shared.root.display(), %failure, "code intel crawl failed");
                if self.state == IndexState::Indexing {
                    self.state = IndexState::Failed;
                    self.failure = Some(failure);
                }
                return;
            }
        };
        crawl.truncated = crawled.truncated.is_some();
        let mut listed: HashSet<String> = crawled
            .inputs
            .iter()
            .map(|input| input.path.clone())
            .collect();
        for (path, skip) in crawled.skipped {
            let Some(reason) = skip_reason(skip) else {
                continue;
            };
            if !crawl.fresher.contains(&path) {
                self.index.skip_file(&path, reason);
                self.on_disk_change(&path);
            }
            listed.insert(path);
        }
        crawl.pending = crawled.inputs.into();
        crawl.listed = Some(listed);
        self.crawl = Some(crawl);
    }

    /// Extracts one batch of a finished crawl's reads, or settles the crawl once none are left.
    fn index_batch(&mut self) {
        let Some(mut crawl) = self.crawl.take() else {
            return;
        };
        let Some(listed) = &crawl.listed else {
            self.crawl = Some(crawl);
            return;
        };
        if !crawl.pending.is_empty() {
            let count = CRAWL_BATCH.min(crawl.pending.len());
            let batch: Vec<SourceInput> = crawl
                .pending
                .drain(..count)
                .filter(|input| !crawl.fresher.contains(&input.path))
                .collect();
            self.upsert(batch);
            self.crawl = Some(crawl);
            return;
        }
        if !crawl.truncated {
            let gone: Vec<String> = self
                .index
                .known_paths()
                .filter(|path| !listed.contains(*path) && !crawl.fresher.contains(*path))
                .map(str::to_owned)
                .collect();
            for path in gone {
                self.index.remove_file(&path);
                self.on_disk_change(&path);
            }
        }
        self.crawl_truncated = crawl.truncated;
        self.state = IndexState::Ready;
        info!(
            root = %self.shared.root.display(),
            indexed = self.index.coverage().indexed,
            truncated = crawl.truncated,
            crawl_ms = crawl.started.elapsed().as_millis() as u64,
            "code intel index ready"
        );
    }

    fn drain_watch(&mut self) {
        let Some(watch) = &mut self.watch else {
            return;
        };
        let changes = watch.drain();
        if changes.overflow && self.crawl.is_none() {
            self.start_crawl();
        }
        let paths: Vec<String> = changes
            .files
            .iter()
            .filter_map(|path| relative_to(&self.shared.root, path))
            .collect();
        if !paths.is_empty() {
            self.apply_disk(paths);
        }
    }

    fn apply_disk(&mut self, paths: Vec<String>) {
        let mut inputs = Vec::new();
        for path in paths {
            if let Some(crawl) = &mut self.crawl {
                crawl.fresher.insert(path.clone());
            }
            match self.read(&path) {
                Disk::Text(source) => inputs.push(SourceInput { path, source }),
                Disk::Skip(reason) => {
                    self.index.skip_file(&path, reason);
                    self.on_disk_change(&path);
                }
                Disk::Gone => self.remove_under(&path),
                Disk::Ignore => {}
            }
        }
        self.upsert(inputs);
    }

    fn read(&self, path: &str) -> Disk {
        match fs::symlink_metadata(self.shared.root.join(path)) {
            Err(_) => return Disk::Gone,
            Ok(metadata) if metadata.is_dir() => return Disk::Ignore,
            Ok(_) => {}
        }
        if Language::from_path(Path::new(path)).is_none() {
            return Disk::Ignore;
        }
        let (Some(runtime), Some(files)) = (&self.runtime, &self.files) else {
            return Disk::Ignore;
        };
        match runtime.block_on(read_confined(files, path, self.limits.max_source_bytes)) {
            Ok(source) => Disk::Text(source),
            Err(skip) => skip_reason(skip).map_or(Disk::Gone, Disk::Skip),
        }
    }

    /// Forgets `path` and, when it was a directory, everything under it.
    fn remove_under(&mut self, path: &str) {
        let prefix = format!("{path}/");
        let gone: Vec<String> = self
            .index
            .known_paths()
            .filter(|known| *known == path || known.starts_with(&prefix))
            .map(str::to_owned)
            .collect();
        for known in gone {
            self.index.remove_file(&known);
            self.on_disk_change(&known);
        }
    }

    fn upsert(&mut self, inputs: Vec<SourceInput>) {
        let paths: Vec<String> = inputs.iter().map(|input| input.path.clone()).collect();
        let outcomes = self.index.upsert_files(inputs);
        for (path, outcome) in paths.iter().zip(outcomes) {
            if outcome != Upsert::Unchanged {
                self.on_disk_change(path);
            }
        }
    }

    fn on_disk_change(&mut self, path: &str) {
        self.disk_changed_at = Some(Instant::now());
        self.report(Scope::Disk, path);
    }

    /// Tells subscribers about `path`'s diagnostics in `scope`: on disk only when they differ
    /// from what they were last told, for an overlay on every accepted revision, which a client
    /// matches against its draft.
    fn report(&mut self, scope: Scope, path: &str) {
        let Some(view) = self.index.file(path, scope.owner()) else {
            self.clear(scope, path.to_owned());
            return;
        };
        let items = query::diagnostics(&view, PositionEncoding::Utf8).items;
        let forgets_clean = scope == Scope::Disk && items.is_empty();
        let key = (scope.clone(), path.to_owned());
        let previous = if forgets_clean {
            self.reported.remove(&key)
        } else {
            self.reported.insert(key, items.clone())
        };
        if scope == Scope::Disk && previous.map_or(forgets_clean, |previous| previous == items) {
            return;
        }
        self.emit(&scope, |encoding| {
            Event::Diagnostics(ScopedReport {
                scope: scope.clone(),
                revision: view.revision,
                report: query::diagnostics(&view, encoding),
            })
        });
    }

    fn clear(&mut self, scope: Scope, path: String) {
        if self
            .reported
            .remove(&(scope.clone(), path.clone()))
            .is_some()
        {
            self.emit(&scope, |_| Event::Cleared {
                scope: scope.clone(),
                path: path.clone(),
            });
        }
    }

    fn emit(&mut self, audience: &Scope, render: impl Fn(PositionEncoding) -> Event) {
        self.seq += 1;
        let seq = self.seq;
        let mut rendered: Vec<(PositionEncoding, Event)> = Vec::new();
        self.subscribers.retain_mut(|subscriber| {
            if !subscriber.hears(audience) {
                return true;
            }
            let event = match rendered
                .iter()
                .find(|(encoding, _)| *encoding == subscriber.encoding)
            {
                Some((_, event)) => event.clone(),
                None => {
                    let event = render(subscriber.encoding);
                    rendered.push((subscriber.encoding, event.clone()));
                    event
                }
            };
            subscriber.deliver(Sequenced { seq, event })
        });
    }

    fn diagnostics_state(
        &self,
        owner: Option<&OverlayOwner>,
        encoding: PositionEncoding,
    ) -> DiagnosticsState {
        let mut reports: Vec<ScopedReport> = self
            .reported
            .keys()
            .filter(|(scope, _)| scope.owner().is_none_or(|scoped| Some(scoped) == owner))
            .filter_map(|(scope, path)| {
                let view = self.index.file(path, scope.owner())?;
                Some(ScopedReport {
                    scope: scope.clone(),
                    revision: view.revision,
                    report: query::diagnostics(&view, encoding),
                })
            })
            .collect();
        reports.sort_by(|left, right| left.report.path.cmp(&right.report.path));
        DiagnosticsState {
            seq: self.seq,
            status: (**self.shared.status.load()).clone(),
            reports,
        }
    }

    fn disk_due(&self) -> bool {
        self.shared.published.load().is_none()
            || self
                .disk_changed_at
                .is_some_and(|since| since.elapsed() >= self.debounce)
    }

    fn schedule_build(&mut self) {
        if self.building || self.state != IndexState::Ready {
            return;
        }
        self.waiters.retain(|_, waiters| {
            waiters.retain(|waiter| {
                waiter
                    .reply
                    .as_ref()
                    .is_none_or(|reply| !reply.is_disconnected())
            });
            !waiters.is_empty()
        });
        let requested = match self.waiters.keys().next() {
            Some(owner) => owner.clone(),
            None if self.disk_due() => None,
            None => return,
        };
        let job = self.index.snapshot_job(requested.as_ref());
        if job.owner().is_none() {
            self.disk_changed_at = None;
        }
        let sender = self.internal_sender.clone();
        let spawned = thread::Builder::new()
            .name(BUILD_THREAD_NAME.to_owned())
            .spawn(move || {
                let snapshot = Arc::new(job.build());
                let _ = sender.send(Internal::Built {
                    requested,
                    snapshot,
                });
            });
        match spawned {
            Ok(_) => self.building = true,
            Err(error) => warn!(%error, "code intel could not start a snapshot build"),
        }
    }

    fn update_status(&mut self) {
        let coverage = self.index.coverage();
        let status = Status {
            state: self.state,
            failure: self.failure.clone(),
            coverage,
            complete: !self.crawl_truncated && coverage.complete(),
            generation: self
                .shared
                .published
                .load()
                .as_ref()
                .map_or(0, |snapshot| snapshot.generation()),
            watching: self.watch.as_mut().is_some_and(Watch::is_live),
        };
        if **self.shared.status.load() == status {
            return;
        }
        self.shared.status.store(Arc::new(status.clone()));
        self.emit(&Scope::Disk, |_| Event::Status(status.clone()));
    }
}
