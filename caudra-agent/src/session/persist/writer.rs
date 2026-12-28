//! Coalescing write-behind cache with transactional SQLite persistence.
//!
//! Apps post session snapshots keyed by session id; the writer thread drains
//! the newest snapshot of every session per wake and performs suffix writes
//! when cursor classification proves the collections are append-only. Deletes
//! travel through the same per-session slot as saves, so
//! whichever the app asked for last is what reaches disk.

use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(test)]
use std::fs;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use caudra_storage::autopilot::{
    DecisionOutcome, StoredAutopilotDecision, StoredAutopilotEngagement,
};
use caudra_storage::cache_warming::{CacheWarmEpisode, CacheWarmLedger, HitSamples};
use caudra_storage::deferred::{self, DeferredRow};
use caudra_storage::engine_decisions::StoredEngineDecision;
use caudra_storage::goal_log::GoalLogWrite;
use caudra_storage::id::SessionId;
use caudra_storage::permission_state::mutation::{
    PermissionCommitReceipt, PermissionMutationError, PermissionOwner, PreparedPermissionMutation,
    permission_databases_shared,
};
use caudra_storage::provider_account_switches::StoredProviderAccountSwitch;
#[cfg(test)]
use caudra_storage::sessions::SESSIONS_DB_FILE;
use caudra_storage::sessions::{
    BackfillStep, CheckpointResult, ProjectionBackfill, SLOW_WRITE_THRESHOLD, SessionCursor,
    SessionDatabase, SessionError, SessionRecreation, WAL_RETENTION_LIMIT_BYTES, eager_load_limit,
    is_leased_here, leased_here, take_checkpoint_stall, take_sync_time,
};
use caudra_storage::state::{WorkspaceTabs, write_workspace_tabs};
use caudra_storage::token_calibration::StoredCalibration;
use caudra_storage::tool_ledger::ToolCall;
use caudra_storage::usage_ledger::{TurnUsage, UsageLedger};
use caudra_storage::{StateClass, StateDir, StorageError, now_epoch};
use event_listener::Event;
use tracing::{info, warn};

use crate::StoredSession;
use crate::peers::{PeerSession, keep_unsaved_spans, unsaved_spans};
use crate::session::control::ControlError;

const SAVE_FAILED_PREFIX: &str = "Session save failed";
const SAVE_RECOVERED: &str = "Session save recovered";
const WORKSPACE_TABS_SAVE_FAILED_PREFIX: &str = "Workspace tabs save failed";
const STORAGE_WARNING_BYTES: u64 = 10 * 1024 * 1024 * 1024;
/// A `-wal` sitting at the retention limit is the designed steady state, so an
/// alarm set there would fire on every burst. Only a WAL that has outgrown what
/// a reset is allowed to keep says checkpoints are not getting through.
const WAL_WARNING_BYTES: u64 = 2 * WAL_RETENTION_LIMIT_BYTES;
/// How much of the load ceiling a session may reach before it is worth saying
/// so. A session only ever grows while it is open, and once it crosses the
/// ceiling it stops loading, so the warning has to arrive with enough room left
/// to act on it.
const SESSION_LOAD_WARNING_PERCENT: usize = 80;
const CHECKPOINT_STALLED: &str = "Session WAL checkpoint made no progress";
const CHECKPOINT_LOCK_HELD: &str = "another process holds the checkpoint";
const WRITER_UNAVAILABLE: &str = "storage writer unavailable";
const WRITER_TIMEOUT: &str = "storage writer operation timed out";
const DECISION_ROW: &str = "decision";
const PROVIDER_ACCOUNT_SWITCH_ROW: &str = "provider account switch";
const WRITER_DRAIN_FAILED: &str = "storage writer stopped with unsaved session operations";
const USAGE_DRAIN_FAILED: &str = "storage writer stopped with unsaved usage contributions";
const PERMISSION_QUEUE_CAPACITY: usize = 16;
const PERMISSION_QUEUE_FULL: &str = "permission mutation queue is full; nothing was enqueued";
const AUTOPILOT_LOG: &str = "autopilot";
const GOAL_LOG: &str = "goal";
/// How long a process that is exiting waits for the shared writer to settle.
const EXIT_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
/// A pass this long, or one that picks up a save queued this long ago, logs
/// what the writer thread was doing, as a single slow write does.
const SLOW_PASS_THRESHOLD: Duration = SLOW_WRITE_THRESHOLD;
const SLOW_PASS: &str = "session writer pass was slow";
const BACKFILL_FAILED: &str = "session facts backfill failed; the session loads as before";
const BACKFILL_DONE: &str = "session facts filled in";
const BACKFILL_SET_ASIDE: &str =
    "session facts backfill set aside until the session opens again; it loads as before";
/// The steps a backfill may lose to a stale read, another connection's write
/// lock, or a WAL a checkpoint could not catch up before it is set aside.
const BACKFILL_SETBACKS: usize = 8;

type Pending = Arc<Mutex<HashMap<SessionId, Entry>>>;
/// Cursors handed to the writer outside the coalescing queue, which keeps one
/// entry per session and would drop a cursor the next save superseded.
type SeededCursors = Arc<Mutex<HashMap<SessionId, SessionCursor>>>;
type PendingWorkspaceTabs = Arc<Mutex<Option<WorkspaceTabsRequest>>>;
/// Turns accumulate rather than coalescing: the ledger sums spend, so a
/// dropped turn is money the lifetime total never learns about.
type PendingUsage = Arc<Mutex<Vec<QueuedUsage>>>;
/// Written after the snapshots queued with them, so the session row a
/// row references is on disk first.
type PendingRows<R> = Arc<Mutex<Vec<QueuedRow<R>>>>;
type PendingWarming = Arc<Mutex<Vec<WarmingWrite>>>;
/// Waiters for the next whole pass, rows included.
type PendingPasses = Arc<Mutex<Vec<Pass>>>;
/// Sessions whose records lack facts of rows written before they kept them,
/// filled in while the writer has nothing else to do.
type PendingBackfills = Arc<Mutex<VecDeque<SessionId>>>;
/// Whoever shows the writer's notices: every front end sharing it.
type Listeners = Arc<Mutex<Vec<flume::Sender<String>>>>;
/// The sessions whose last save or delete failed, until one succeeds.
type Failing = Arc<Mutex<HashSet<SessionId>>>;
/// The sessions a state directory's writers may recreate, by the version their delete left.
type Recreations = Arc<Mutex<HashMap<SessionId, SessionRecreation>>>;
/// The pass the writer holds before, and what releases it.
#[cfg(debug_assertions)]
type Gate = Arc<Mutex<Option<(flume::Sender<()>, flume::Receiver<()>)>>>;

/// Every state directory's writer this process shares, so one thread and one
/// connection serve all of its sessions there.
static SHARED_WRITERS: Mutex<Vec<(StateDir, Weak<SessionWriter>)>> = Mutex::new(Vec::new());

/// What each state directory's writers in this process may recreate. A recreation outlives the
/// writer that deleted the session: a UI restart stops that writer while the session's tab,
/// emptied and dropped, stays open, and the next writer is the one that saves it again. It
/// lasts while the tab holds the session's lease: the next delete forgets the released ones.
static RECREATIONS: Mutex<Vec<(StateDir, Recreations)>> = Mutex::new(Vec::new());

type DeleteCallback = Box<dyn FnOnce(Result<(), SessionError>) + Send>;
type SaveCallback = flume::Sender<Result<(), SessionError>>;
pub type PermissionMutationAcknowledgment =
    flume::Receiver<Result<PermissionCommitReceipt, PermissionMutationError>>;

/// A wait for the next whole pass.
enum Pass {
    Flushed(SaveCallback),
    /// The pass, then what a checked shutdown would report, the writer still
    /// running.
    Settled(SaveCallback),
    /// The pass, told to everyone who asked for it at once.
    Shared(Notifying),
}

/// One pass's notice to everyone waiting for it, however many of them asked.
#[derive(Debug, Default)]
pub struct PassNotice {
    given: AtomicBool,
    event: Event,
}

impl PassNotice {
    /// Returns once the pass is done, or once the writer let go of it unwritten.
    pub async fn given(&self) {
        loop {
            if self.given.load(Ordering::Acquire) {
                return;
            }
            let listener = self.event.listen();
            if self.given.load(Ordering::Acquire) {
                return;
            }
            listener.await;
        }
    }
}

/// The writer's hold on a [`PassNotice`], which gives the notice as it lets go: after the pass,
/// or unwritten when the writer stops.
struct Notifying(Arc<PassNotice>);

impl Drop for Notifying {
    fn drop(&mut self) {
        self.0.given.store(true, Ordering::Release);
        self.0.event.notify(usize::MAX);
    }
}

struct PermissionWrite {
    prepared: PreparedPermissionMutation,
    done: flume::Sender<Result<PermissionCommitReceipt, PermissionMutationError>>,
}

#[derive(Clone)]
pub struct PermissionMutationWriter {
    pending: flume::Sender<PermissionWrite>,
    wake: Weak<flume::Sender<()>>,
}

impl PermissionMutationWriter {
    pub fn submit(
        &self,
        prepared: PreparedPermissionMutation,
    ) -> Result<PermissionMutationAcknowledgment, PermissionMutationError> {
        let wake = self.wake.upgrade().ok_or_else(writer_gone)?;
        let (done, receiver) = flume::bounded(1);
        match self.pending.try_send(PermissionWrite { prepared, done }) {
            Ok(()) => {}
            Err(flume::TrySendError::Full(_)) => {
                let error = StorageError::Io(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    PERMISSION_QUEUE_FULL,
                ));
                return Err(SessionError::from(error).into());
            }
            Err(flume::TrySendError::Disconnected(_)) => return Err(writer_gone().into()),
        }
        match wake.try_send(()) {
            Ok(()) | Err(flume::TrySendError::Full(())) => Ok(receiver),
            Err(flume::TrySendError::Disconnected(())) => Err(writer_gone().into()),
        }
    }
}

/// One slot per session, holding whatever the app asked for last. Deletes
/// used to ride a side channel, where a flush queued before a delete could
/// drain a save enqueued after it, so the delete unlinked a session the app
/// had just saved.
enum Entry {
    Save(QueuedSave),
    Delete(DeleteCallback),
}

/// The newest snapshot of a session and everyone waiting for it. A newer
/// snapshot takes over the waiters of the one it replaces: it is causally
/// later, so its commit is what makes their state durable.
struct QueuedSave {
    session: Arc<StoredSession>,
    waiters: Vec<SaveCallback>,
    queued: Instant,
}

impl Entry {
    fn save(session: Arc<StoredSession>, waiter: Option<SaveCallback>) -> Self {
        Self::Save(QueuedSave {
            session,
            waiters: waiter.into_iter().collect(),
            queued: Instant::now(),
        })
    }
}

impl QueuedSave {
    fn take_over(&mut self, older: Self) {
        self.waiters.extend(older.waiters);
        self.queued = self.queued.min(older.queued);
    }

    fn resolve(&mut self, result: Result<(), SessionError>) {
        let Some(last) = self.waiters.pop() else {
            return;
        };
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(
                result
                    .as_ref()
                    .map(|&()| ())
                    .map_err(|error| StorageError::Io(io::Error::other(error.to_string())).into()),
            );
        }
        let _ = last.send(result);
    }
}

struct WorkspaceTabsRequest {
    cwd: PathBuf,
    tabs: WorkspaceTabs,
}

#[cfg_attr(test, derive(Debug, Clone, PartialEq))]
struct QueuedUsage {
    turn: TurnUsage,
    enqueued_at: u64,
}

#[derive(Clone)]
struct QueuedRow<R> {
    session_id: SessionId,
    row: R,
}

/// One write to the cache-warming tables. Dropped with a warning on failure:
/// they describe spend the usage ledger already holds, not spend itself.
pub enum WarmingWrite {
    Episode(Box<CacheWarmEpisode>),
    Samples(Vec<HitSamples>),
}

/// One change to a session's autopilot log. They are written in the order
/// they were queued, so a settle never overtakes the decision it updates.
#[derive(Clone)]
pub enum AutopilotWrite {
    Decision(Box<StoredAutopilotDecision>),
    Settle { seq: u64, outcome: DecisionOutcome },
    Engaged(StoredAutopilotEngagement),
    Ended(StoredAutopilotEngagement),
}

pub struct SessionWriter {
    pending: Pending,
    seeded_cursors: SeededCursors,
    wake: Arc<flume::Sender<()>>,
    workspace_tabs: PendingWorkspaceTabs,
    usage: PendingUsage,
    autopilot_writes: PendingRows<AutopilotWrite>,
    goal_writes: PendingRows<GoalLogWrite>,
    engine_decisions: PendingRows<StoredEngineDecision>,
    provider_account_switches: PendingRows<StoredProviderAccountSwitch>,
    warming: PendingWarming,
    passes: PendingPasses,
    backfills: PendingBackfills,
    listeners: Listeners,
    /// Where tool activity and calibrations are held for their deferred write.
    dir: StateDir,
    done_rx: flume::Receiver<Result<(), SessionError>>,
    thread: JoinHandle<()>,
    generation: Arc<AtomicU64>,
    failing: Failing,
    permission_mutations: flume::Sender<PermissionWrite>,
    #[cfg(debug_assertions)]
    failing_save_sync: Mutex<Option<SessionError>>,
    #[cfg(debug_assertions)]
    gate: Gate,
    #[cfg(debug_assertions)]
    passes_asked: Mutex<Option<flume::Sender<()>>>,
}

/// Holds the writer before its next pass until dropped.
#[cfg(debug_assertions)]
#[must_use = "the writer resumes as soon as this drops"]
pub struct WriterPause {
    _release: flume::Sender<()>,
    passes: flume::Receiver<()>,
}

#[cfg(debug_assertions)]
impl WriterPause {
    /// Hears each pass asked of the writer since it was paused, as a save's
    /// barrier asks for one.
    pub fn passes(&self) -> &flume::Receiver<()> {
        &self.passes
    }
}

impl SessionWriter {
    pub fn new(dir: StateDir, warn_tx: flume::Sender<String>) -> Self {
        let pending: Pending = Arc::default();
        let seeded_cursors: SeededCursors = Arc::default();
        let writer_seeded_cursors = Arc::clone(&seeded_cursors);
        let writer_pending = Arc::clone(&pending);
        let workspace_tabs: PendingWorkspaceTabs = Arc::default();
        let writer_workspace_tabs = Arc::clone(&workspace_tabs);
        let usage: PendingUsage = Arc::default();
        let writer_usage = Arc::clone(&usage);
        let autopilot_writes: PendingRows<AutopilotWrite> = Arc::default();
        let writer_autopilot_writes = Arc::clone(&autopilot_writes);
        let goal_writes: PendingRows<GoalLogWrite> = Arc::default();
        let writer_goal_writes = Arc::clone(&goal_writes);
        let engine_decisions: PendingRows<StoredEngineDecision> = Arc::default();
        let writer_engine_decisions = Arc::clone(&engine_decisions);
        let provider_account_switches: PendingRows<StoredProviderAccountSwitch> = Arc::default();
        let writer_provider_account_switches = Arc::clone(&provider_account_switches);
        let warming: PendingWarming = Arc::default();
        let writer_warming = Arc::clone(&warming);
        let passes: PendingPasses = Arc::default();
        let writer_passes = Arc::clone(&passes);
        let backfills: PendingBackfills = Arc::default();
        let writer_backfills = Arc::clone(&backfills);
        let listeners: Listeners = Arc::new(Mutex::new(vec![warn_tx]));
        let writer_listeners = Arc::clone(&listeners);
        #[cfg(debug_assertions)]
        let gate: Gate = Arc::default();
        #[cfg(debug_assertions)]
        let writer_gate = Arc::clone(&gate);
        let (wake, wake_rx) = flume::bounded::<()>(1);
        let wake = Arc::new(wake);
        let (done_tx, done_rx) = flume::bounded(1);
        let generation: Arc<AtomicU64> = Arc::default();
        let writer_generation = Arc::clone(&generation);
        let failing: Failing = Arc::default();
        let writer_failing = Arc::clone(&failing);
        let (permission_mutations, permission_mutations_rx) =
            flume::bounded(PERMISSION_QUEUE_CAPACITY);

        let writer_dir = dir.clone();
        let writer_recreations = recreations(&dir);
        let thread = std::thread::Builder::new()
            .name("storage-writer".into())
            .spawn(move || {
                let mut writer = Writer {
                    dir: writer_dir,
                    listeners: writer_listeners,
                    database: None,
                    ledger: None,
                    cursors: HashMap::new(),
                    seeded_cursors: writer_seeded_cursors,
                    autopilot_writes: writer_autopilot_writes,
                    goal_writes: writer_goal_writes,
                    engine_decisions: writer_engine_decisions,
                    provider_account_switches: writer_provider_account_switches,
                    warming: writer_warming,
                    passes: writer_passes,
                    backfills: writer_backfills,
                    backfilling: VecDeque::new(),
                    warm_ledger: None,
                    deleted_sessions: writer_recreations,
                    failing: writer_failing,
                    workspace_tabs_errors: HashMap::new(),
                    size_warning_level: 0,
                    session_size_warned: HashSet::new(),
                    wal_warning_active: false,
                    generation: writer_generation,
                    permission_mutations: permission_mutations_rx,
                };
                loop {
                    match wake_rx.try_recv() {
                        Ok(()) => {}
                        Err(flume::TryRecvError::Disconnected) => break,
                        Err(flume::TryRecvError::Empty) => {
                            if writer.backfill_step() {
                                continue;
                            }
                            if wake_rx.recv().is_err() {
                                break;
                            }
                        }
                    }
                    #[cfg(debug_assertions)]
                    hold_at_gate(&writer_gate);
                    writer.drain(&writer_pending, &writer_workspace_tabs, &writer_usage);
                }
                let result = writer.finish(&writer_pending, &writer_workspace_tabs, &writer_usage);
                drop(writer);
                let _ = done_tx.send(result);
            })
            .expect("failed to spawn storage writer thread");

        Self {
            pending,
            seeded_cursors,
            wake,
            workspace_tabs,
            usage,
            autopilot_writes,
            goal_writes,
            engine_decisions,
            provider_account_switches,
            warming,
            passes,
            backfills,
            listeners,
            dir,
            done_rx,
            thread,
            generation,
            failing,
            permission_mutations,
            #[cfg(debug_assertions)]
            failing_save_sync: Mutex::default(),
            #[cfg(debug_assertions)]
            gate,
            #[cfg(debug_assertions)]
            passes_asked: Mutex::default(),
        }
    }

    /// The writer every session in `dir` this process opens shares, whichever
    /// front end runs it. Its notices reach whoever [`Self::listen`]s, or the
    /// log while nobody does; it stops once the last session holding it lets
    /// go.
    pub fn shared(dir: &StateDir) -> Arc<Self> {
        let mut writers = SHARED_WRITERS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        writers.retain(|(_, writer)| writer.strong_count() > 0);
        if let Some(writer) = live(&writers, dir) {
            return writer;
        }
        let writer = Arc::new(Self::new(dir.clone(), flume::unbounded().0));
        writers.push((dir.clone(), Arc::downgrade(&writer)));
        writer
    }

    /// The writer the sessions in `dir` share, while any of them holds it.
    /// Held from before the sessions stop, it outlives them, so
    /// [`Self::settle_before_exit`] still finds what they handed it.
    pub fn running(dir: &StateDir) -> Option<Arc<Self>> {
        live(
            &SHARED_WRITERS
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            dir,
        )
    }

    /// [`Self::settle`]s for a while: the last word of a process that is
    /// exiting, a session it ran still stopping or not.
    pub fn settle_before_exit(&self) -> Result<(), SessionError> {
        self.settle(EXIT_SETTLE_TIMEOUT)
    }

    /// Sends the writer's notices to `warnings` as well, until its receiver
    /// is dropped.
    pub fn listen(&self, warnings: flume::Sender<String>) {
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(warnings);
    }

    /// Holds the writer before its next pass, so what is queued meanwhile
    /// waits, until the returned guard drops.
    #[cfg(debug_assertions)]
    pub fn pause(&self) -> WriterPause {
        let (entered, on_entered) = flume::bounded(1);
        let (release, held) = flume::bounded(0);
        let (asked, passes) = flume::unbounded();
        *self.gate.lock().unwrap_or_else(|e| e.into_inner()) = Some((entered, held));
        let _ = self.wake.try_send(());
        on_entered
            .recv()
            .expect("the storage writer stopped before it could be paused");
        *self.passes_asked.lock().unwrap_or_else(|e| e.into_inner()) = Some(asked);
        WriterPause {
            _release: release,
            passes,
        }
    }

    /// Makes the next `save_sync` fail with `error` without touching storage,
    /// as a locked database would.
    #[cfg(debug_assertions)]
    pub fn fail_next_save_sync(&self, error: SessionError) {
        *self
            .failing_save_sync
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(error);
    }

    /// Counts stored-session changes this process has made. A view built from
    /// a disk query holds the value it read at and re-queries when it moves;
    /// nothing else tells it that a session it is showing has been retitled or
    /// erased, because those rows are not the ones the event loop publishes.
    /// A session whose last save or delete failed, while one does. Stopping the writer then
    /// fails, so whatever stops it refuses to start meanwhile.
    pub fn failing_session(&self) -> Option<SessionId> {
        lock(&self.failing).iter().next().copied()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Records what a turn spent. Never coalesced and never dropped on a
    /// superseding write: two turns in one bucket must both reach the sum.
    pub fn record_usage(&self, turn: TurnUsage) {
        let usage = QueuedUsage {
            turn,
            enqueued_at: now_epoch(),
        };
        self.usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(usage);
        match self.wake.try_send(()) {
            Ok(()) | Err(flume::TrySendError::Full(())) => {}
            Err(flume::TrySendError::Disconnected(())) => {
                warn!("storage writer unavailable; turn spend may not be recorded");
            }
        }
    }

    /// Records what one finished tool call did. Held for a deferred write: a
    /// crash may lose the last second of activity, never count a call twice.
    pub fn record_tool_call(&self, call: ToolCall) {
        deferred::hold(
            &self.dir,
            DeferredRow::ToolCall {
                call,
                at: now_epoch(),
            },
        );
    }

    /// Changes the autopilot log of `session_id`, whose row must already exist
    /// or be queued. Never coalesced: the log keeps every decision and what
    /// became of it.
    pub fn record_autopilot(&self, session_id: SessionId, write: AutopilotWrite) {
        self.queue_log_write(&self.autopilot_writes, session_id, write, AUTOPILOT_LOG);
    }

    /// The changes to `session_id`'s autopilot log not yet written, oldest
    /// first. A change leaves the queue only once written, so a read of the
    /// log that starts after this call holds every change it does not list.
    pub fn unwritten_autopilot(&self, session_id: SessionId) -> Vec<AutopilotWrite> {
        unwritten(&self.autopilot_writes, session_id)
    }

    /// Changes the goal log of `session_id`, as [`Self::record_autopilot`]
    /// changes the autopilot log.
    pub fn record_goal_log(&self, session_id: SessionId, write: GoalLogWrite) {
        self.queue_log_write(&self.goal_writes, session_id, write, GOAL_LOG);
    }

    /// The changes to `session_id`'s goal log not yet written, as
    /// [`Self::unwritten_autopilot`] lists the autopilot log's.
    pub fn unwritten_goal_log(&self, session_id: SessionId) -> Vec<GoalLogWrite> {
        unwritten(&self.goal_writes, session_id)
    }

    /// Never coalesced: a log keeps every change made to it.
    fn queue_log_write<R>(
        &self,
        pending: &PendingRows<R>,
        session_id: SessionId,
        row: R,
        log: &'static str,
    ) {
        pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(QueuedRow { session_id, row });
        match self.wake.try_send(()) {
            Ok(()) | Err(flume::TrySendError::Full(())) => {}
            Err(flume::TrySendError::Disconnected(())) => {
                warn!(%session_id, log, "storage writer unavailable; a log entry may not be recorded");
            }
        }
    }

    /// Keeps a decision-engine transcript row for `session_id`, whose row must
    /// already exist or be queued. Never coalesced: the transcript shows every
    /// one.
    pub fn record_engine_decision(&self, session_id: SessionId, decision: StoredEngineDecision) {
        self.queue_row(&self.engine_decisions, session_id, decision, DECISION_ROW);
    }

    /// Keeps a provider account switch transcript row for `session_id`, on the same
    /// terms as [`Self::record_engine_decision`].
    pub fn record_provider_account_switch(
        &self,
        session_id: SessionId,
        switch: StoredProviderAccountSwitch,
    ) {
        self.queue_row(
            &self.provider_account_switches,
            session_id,
            switch,
            PROVIDER_ACCOUNT_SWITCH_ROW,
        );
    }

    pub fn record_cache_warm(&self, write: WarmingWrite) {
        self.warming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(write);
        if let Err(flume::TrySendError::Disconnected(())) = self.wake.try_send(()) {
            warn!("storage writer unavailable; a cache-warming record may not be kept");
        }
    }

    pub fn record_calibration(&self, calibration: StoredCalibration) {
        deferred::hold(&self.dir, DeferredRow::Calibration(calibration));
    }

    fn queue_row<T>(&self, rows: &PendingRows<T>, session_id: SessionId, row: T, kind: &str) {
        rows.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(QueuedRow { session_id, row });
        match self.wake.try_send(()) {
            Ok(()) | Err(flume::TrySendError::Full(())) => {}
            Err(flume::TrySendError::Disconnected(())) => {
                warn!(%session_id, kind, "storage writer unavailable; a transcript row may not be recorded");
            }
        }
    }

    pub fn send(&self, session: Arc<StoredSession>) {
        self.enqueue(session.id, Entry::save(session, None));
    }

    /// Hands over the cursor a load produced, so the first save of a resumed
    /// session is a delta. Without it that save rewrites every payload the
    /// session holds, which on a large transcript costs seconds of startup.
    pub fn adopt_cursor(&self, cursor: SessionCursor) {
        self.seeded_cursors
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(cursor.session_id(), cursor);
    }

    /// Fills in the facts session `id`'s record lacks of rows written before
    /// it kept them, one bounded batch at a time whenever the writer has
    /// nothing else to do. A save waits for at most the batch in hand.
    pub fn backfill(&self, id: SessionId) {
        {
            let mut queued = lock(&self.backfills);
            if queued.contains(&id) {
                return;
            }
            queued.push_back(id);
        }
        let _ = self.wake.try_send(());
    }

    #[cfg(test)]
    pub(crate) fn seeded_write_version(&self, id: SessionId) -> Option<i64> {
        self.seeded_cursors
            .lock()
            .unwrap()
            .get(&id)
            .map(SessionCursor::write_version)
    }

    pub fn save_sync(&self, session: Arc<StoredSession>) -> Result<(), SessionError> {
        self.save_acked(session)
            .recv()
            .unwrap_or_else(|_| Err(writer_gone()))
    }

    /// Queues `session` here, so it keeps its place among this caller's
    /// saves, and hands back what its commit reports for someone else to
    /// wait on.
    pub fn save_acked(&self, session: Arc<StoredSession>) -> SaveAcknowledgment {
        let (done_tx, done_rx) = flume::bounded(1);
        #[cfg(debug_assertions)]
        if let Some(error) = self
            .failing_save_sync
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = done_tx.send(Err(error));
            return done_rx.into();
        }
        self.enqueue(session.id, Entry::save(session, Some(done_tx)));
        done_rx.into()
    }

    pub fn save_sync_timeout(
        &self,
        session: Arc<StoredSession>,
        timeout: Duration,
    ) -> Result<(), SessionError> {
        self.save_answered(session)
            .recv_timeout(timeout)
            .map_err(writer_wait_error)?
    }

    /// Queues a save without waiting for it: its result comes on the
    /// receiver once written.
    pub fn save_answered(
        &self,
        session: Arc<StoredSession>,
    ) -> flume::Receiver<Result<(), SessionError>> {
        let (done_tx, done_rx) = flume::bounded(1);
        self.enqueue(session.id, Entry::save(session, Some(done_tx)));
        done_rx
    }

    /// Answers once a whole pass that starts after this call is done: every
    /// snapshot and row queued before it is on disk, or was refused with a
    /// warning as rows are.
    pub fn flushed(&self) -> SaveAcknowledgment {
        self.pass(Pass::Flushed)
    }

    /// Waits up to `timeout` for a whole pass that starts after this call,
    /// then flushes the held rows and checkpoints the database. Reports what
    /// [`Self::shutdown_checked`] would, a write still failing included, but
    /// leaves the writer running for whoever else shares it: a front end's
    /// last word before it lets go.
    pub fn settle(&self, timeout: Duration) -> Result<(), SessionError> {
        self.pass(Pass::Settled)
            .recv_timeout(timeout)
            .map_err(writer_wait_error)?
    }

    /// Covers `acks`, the saves a caller submitted since its last barrier, and
    /// a pass that starts now, for the rows queued alongside them. `failed` is
    /// a failure among them the caller already heard.
    pub fn barrier(&self, acks: Vec<SaveAcknowledgment>, failed: Option<SessionError>) -> Barrier {
        Barrier {
            acks,
            pass: self.flushed(),
            failed,
        }
    }

    /// [`Self::flushed`] for any number of waiters: everyone who asks before the next pass
    /// starts shares one notice, so a wait adds nothing to what the writer holds, and a waiter
    /// that gives up leaves nothing behind.
    pub fn pass_notice(&self) -> Arc<PassNotice> {
        let mut passes = self.passes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(notice) = passes.iter().find_map(|pass| match pass {
            Pass::Shared(Notifying(notice)) => Some(Arc::clone(notice)),
            Pass::Flushed(_) | Pass::Settled(_) => None,
        }) {
            drop(passes);
            self.tell_pass_asked();
            return notice;
        }
        let notice = Arc::<PassNotice>::default();
        passes.push(Pass::Shared(Notifying(Arc::clone(&notice))));
        drop(passes);
        self.ask_pass();
        notice
    }

    fn tell_pass_asked(&self) {
        #[cfg(debug_assertions)]
        if let Some(asked) = &*self.passes_asked.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = asked.send(());
        }
    }

    /// The passes asked for and not yet started.
    #[cfg(debug_assertions)]
    pub fn passes_waiting(&self) -> usize {
        self.passes.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn pass(&self, pass: fn(SaveCallback) -> Pass) -> SaveAcknowledgment {
        let (done, ack) = flume::bounded(1);
        self.passes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pass(done));
        self.ask_pass();
        ack.into()
    }

    fn ask_pass(&self) {
        self.tell_pass_asked();
        if let Err(flume::TrySendError::Disconnected(())) = self.wake.try_send(()) {
            for pass in mem::take(&mut *self.passes.lock().unwrap_or_else(|e| e.into_inner())) {
                match pass {
                    Pass::Flushed(done) | Pass::Settled(done) => {
                        let _ = done.send(Err(writer_gone()));
                    }
                    Pass::Shared(_) => {}
                }
            }
        }
    }

    pub fn submit_permission_mutation(
        &self,
        prepared: PreparedPermissionMutation,
    ) -> Result<PermissionMutationAcknowledgment, PermissionMutationError> {
        self.permission_mutation_writer().submit(prepared)
    }

    pub fn permission_mutation_writer(&self) -> PermissionMutationWriter {
        PermissionMutationWriter {
            pending: self.permission_mutations.clone(),
            wake: Arc::downgrade(&self.wake),
        }
    }

    /// Queue deletion on the writer thread; `done` fires after the canonical
    /// row is gone and external cleanup is durably queued. Deleting a session
    /// that was never written reports success, and a later save supersedes it.
    pub fn delete(
        &self,
        id: SessionId,
        done: impl FnOnce(Result<(), SessionError>) + Send + 'static,
    ) {
        self.enqueue(id, Entry::Delete(Box::new(done)));
    }

    pub fn delete_sync(&self, id: SessionId) -> Result<(), SessionError> {
        let (done_tx, done_rx) = flume::bounded(1);
        self.delete(id, move |result| {
            let _ = done_tx.send(result);
        });
        done_rx.recv().unwrap_or_else(|_| Err(writer_gone()))
    }

    pub fn persist_workspace_tabs(&self, cwd: PathBuf, tabs: WorkspaceTabs) {
        *self
            .workspace_tabs
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(WorkspaceTabsRequest { cwd, tabs });
        match self.wake.try_send(()) {
            Ok(()) | Err(flume::TrySendError::Full(())) => {}
            Err(flume::TrySendError::Disconnected(())) => {
                warn!("storage writer unavailable; workspace tabs may not be saved");
            }
        }
    }

    fn enqueue(&self, id: SessionId, entry: Entry) {
        let superseded = supersede(&mut lock(&self.pending), id, entry);
        if let Some(superseded) = superseded {
            resolve_entry(superseded, Err(superseded_error(id)));
        }
        // One token is enough because a wake drains the whole coalesced map.
        // Keeping this bounded prevents a stalled disk from accumulating a
        // second unbounded queue beside the snapshots.
        match self.wake.try_send(()) {
            Ok(()) | Err(flume::TrySendError::Full(())) => {}
            Err(flume::TrySendError::Disconnected(())) => {
                if let Some(entry) = lock(&self.pending).remove(&id) {
                    resolve_entry(entry, Err(writer_gone()));
                }
            }
        }
    }

    pub fn shutdown(self, timeout: Duration) {
        drop(self.wake);
        if self.done_rx.recv_timeout(timeout).is_err() {
            warn!("storage writer did not drain within {timeout:?}");
        }
    }

    pub fn shutdown_checked(self, timeout: Duration) -> Result<(), SessionError> {
        drop(self.wake);
        let result = self
            .done_rx
            .recv_timeout(timeout)
            .map_err(writer_wait_error)?;
        self.thread.join().map_err(|_| writer_gone())?;
        result
    }
}

/// The recreations of `dir`, kept while a writer holds them or one is left.
fn recreations(dir: &StateDir) -> Recreations {
    let mut all = RECREATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    all.retain(|(_, recreations)| {
        Arc::strong_count(recreations) > 1
            || !recreations
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_empty()
    });
    if let Some((_, recreations)) = all.iter().find(|(kept, _)| kept == dir) {
        return Arc::clone(recreations);
    }
    let recreations = Recreations::default();
    all.push((dir.clone(), Arc::clone(&recreations)));
    recreations
}

/// The shared writer of `dir`, while any session holds it.
fn live(writers: &[(StateDir, Weak<SessionWriter>)], dir: &StateDir) -> Option<Arc<SessionWriter>> {
    writers
        .iter()
        .find(|(shared, _)| shared == dir)
        .and_then(|(_, writer)| writer.upgrade())
}

#[cfg(debug_assertions)]
fn hold_at_gate(gate: &Gate) {
    let held = gate.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some((entered, released)) = held {
        let _ = entered.send(());
        let _ = released.recv();
    }
}

/// What a save reports once it is stored: a write of the session writer's own, or a save a
/// session's runtime made of a client's state. The runtime's answer stays a [`ControlError`]
/// until it is read, and one the runtime dropped unanswered reads as its session closing.
#[derive(Debug)]
pub struct SaveAcknowledgment(Answer);

#[derive(Debug)]
enum Answer {
    Written(flume::Receiver<Result<(), SessionError>>),
    Kept(flume::Receiver<Result<(), ControlError>>),
}

impl From<flume::Receiver<Result<(), SessionError>>> for SaveAcknowledgment {
    fn from(written: flume::Receiver<Result<(), SessionError>>) -> Self {
        Self(Answer::Written(written))
    }
}

impl From<flume::Receiver<Result<(), ControlError>>> for SaveAcknowledgment {
    fn from(kept: flume::Receiver<Result<(), ControlError>>) -> Self {
        Self(Answer::Kept(kept))
    }
}

impl SaveAcknowledgment {
    pub fn recv(&self) -> Result<Result<(), SessionError>, flume::RecvError> {
        match &self.0 {
            Answer::Written(written) => written.recv(),
            Answer::Kept(kept) => Ok(kept_answer(kept.recv().ok())),
        }
    }

    pub async fn recv_async(&self) -> Result<Result<(), SessionError>, flume::RecvError> {
        match &self.0 {
            Answer::Written(written) => written.recv_async().await,
            Answer::Kept(kept) => Ok(kept_answer(kept.recv_async().await.ok())),
        }
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Result<(), SessionError>, flume::RecvTimeoutError> {
        match &self.0 {
            Answer::Written(written) => written.recv_timeout(timeout),
            Answer::Kept(kept) => match kept.recv_timeout(timeout) {
                Err(flume::RecvTimeoutError::Timeout) => Err(flume::RecvTimeoutError::Timeout),
                answer => Ok(kept_answer(answer.ok())),
            },
        }
    }

    pub fn try_recv(&self) -> Result<Result<(), SessionError>, flume::TryRecvError> {
        match &self.0 {
            Answer::Written(written) => written.try_recv(),
            Answer::Kept(kept) => match kept.try_recv() {
                Err(flume::TryRecvError::Empty) => Err(flume::TryRecvError::Empty),
                answer => Ok(kept_answer(answer.ok())),
            },
        }
    }

    /// Adds the answer to `selector`, which hands it to `answered`.
    pub fn select<'a, T: 'a>(
        &'a self,
        selector: flume::Selector<'a, T>,
        mut answered: impl FnMut(Result<Result<(), SessionError>, flume::RecvError>) -> T + 'a,
    ) -> flume::Selector<'a, T> {
        match &self.0 {
            Answer::Written(written) => selector.recv(written, answered),
            Answer::Kept(kept) => {
                selector.recv(kept, move |answer| answered(Ok(kept_answer(answer.ok()))))
            }
        }
    }
}

fn kept_answer(answer: Option<Result<(), ControlError>>) -> Result<(), SessionError> {
    answer
        .unwrap_or(Err(ControlError::Closed))
        .map_err(|error| StorageError::Io(io::Error::other(error)).into())
}

/// Waits for what a save's commit reports without blocking the executor.
pub async fn acknowledged(ack: SaveAcknowledgment) -> Result<(), SessionError> {
    ack.recv_async()
        .await
        .unwrap_or_else(|_| Err(writer_gone()))
}

/// What a save's commit reported, or `None` while it is still on its way.
pub fn answered(ack: &SaveAcknowledgment) -> Option<Result<(), SessionError>> {
    match ack.try_recv() {
        Ok(result) => Some(result),
        Err(flume::TryRecvError::Empty) => None,
        Err(flume::TryRecvError::Disconnected) => Some(Err(writer_gone())),
    }
}

/// Every session write a caller submitted since its previous barrier, and a
/// writer pass behind them for the rows queued alongside.
#[must_use = "a barrier reports nothing until it is awaited"]
pub struct Barrier {
    acks: Vec<SaveAcknowledgment>,
    pass: SaveAcknowledgment,
    failed: Option<SessionError>,
}

impl Barrier {
    /// Succeeds only once every covered write has, and reports the first
    /// that failed.
    pub async fn acked(self) -> Result<(), SessionError> {
        let mut first_failure = self.failed;
        for ack in self.acks.into_iter().chain([self.pass]) {
            if let Err(error) = acknowledged(ack).await {
                first_failure.get_or_insert(error);
            }
        }
        first_failure.map_or(Ok(()), Err)
    }

    /// [`Self::acked`] for a caller that polls: `None` while a covered write
    /// or the pass is still on its way.
    pub fn answered(&mut self) -> Option<Result<(), SessionError>> {
        let failed = &mut self.failed;
        self.acks.retain(|ack| match answered(ack) {
            None => true,
            Some(result) => {
                if let Err(error) = result {
                    failed.get_or_insert(error);
                }
                false
            }
        });
        if !self.acks.is_empty() {
            return None;
        }
        let pass = answered(&self.pass)?;
        Some(self.failed.take().map_or(pass, Err))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn claim<R>(pending: &PendingRows<R>) -> Vec<QueuedRow<R>> {
    mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()))
}

fn unwritten<R: Clone>(pending: &PendingRows<R>, session_id: SessionId) -> Vec<R> {
    pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|queued| queued.session_id == session_id)
        .map(|queued| queued.row.clone())
        .collect()
}

/// A copy of the queue, which keeps it until [`drain_written`] drops what was
/// written, so a reader between the two still finds it unwritten.
fn snapshot<R: Clone>(pending: &PendingRows<R>) -> Vec<QueuedRow<R>> {
    pending.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn drain_written<R>(pending: &PendingRows<R>, written: usize) {
    pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..written);
}

fn writer_gone() -> SessionError {
    StorageError::Io(io::Error::other(WRITER_UNAVAILABLE)).into()
}

fn writer_wait_error(error: flume::RecvTimeoutError) -> SessionError {
    match error {
        flume::RecvTimeoutError::Timeout => {
            StorageError::Io(io::Error::new(io::ErrorKind::TimedOut, WRITER_TIMEOUT)).into()
        }
        flume::RecvTimeoutError::Disconnected => writer_gone(),
    }
}

fn superseded_error(id: SessionId) -> SessionError {
    StorageError::Io(io::Error::other(format!(
        "storage operation for session {id} was superseded by a newer operation"
    )))
    .into()
}

/// Puts `entry` in the session's slot and returns what it displaced and did
/// not take over: a newer save inherits an older save's waiters, while
/// anything a delete replaces, or a delete a save replaces, is superseded.
fn supersede(
    pending: &mut HashMap<SessionId, Entry>,
    id: SessionId,
    entry: Entry,
) -> Option<Entry> {
    match (pending.remove(&id), entry) {
        (Some(Entry::Save(older)), Entry::Save(mut newer)) => {
            newer.take_over(older);
            pending.insert(id, Entry::Save(newer));
            None
        }
        (previous, entry) => {
            pending.insert(id, entry);
            previous
        }
    }
}

fn resolve_entry(entry: Entry, result: Result<(), SessionError>) {
    match entry {
        Entry::Delete(done) => done(result),
        Entry::Save(mut save) => save.resolve(result),
    }
}

/// What one pass took off the session queue: one entry per session, and how
/// long the oldest save among them had waited.
struct Claimed {
    sessions: usize,
    longest_wait: Duration,
}

/// A session's backfill under way, with what it filled so far and the time
/// its batches took, for the line it logs once done.
struct Backfilling {
    run: ProjectionBackfill,
    started: Instant,
    busy: Duration,
    steps: usize,
    streams: usize,
    discarded: usize,
    setbacks: usize,
}

impl Backfilling {
    fn new(session_id: SessionId) -> Self {
        Self {
            run: ProjectionBackfill::new(session_id),
            started: Instant::now(),
            busy: Duration::ZERO,
            steps: 0,
            streams: 0,
            discarded: 0,
            setbacks: 0,
        }
    }

    fn add(&mut self, step: &BackfillStep, took: Duration) {
        self.busy += took;
        self.steps += 1;
        self.streams += step.streams;
        self.discarded += usize::from(step.discarded);
        self.setbacks += usize::from(step.discarded);
    }

    fn session_id(&self) -> SessionId {
        self.run.session_id()
    }
}

/// Everything the writer thread owns. It never leaves that thread, so nothing
/// here needs a lock.
struct Writer {
    dir: StateDir,
    listeners: Listeners,
    database: Option<SessionDatabase>,
    ledger: Option<UsageLedger>,
    cursors: HashMap<SessionId, SessionCursor>,
    seeded_cursors: SeededCursors,
    autopilot_writes: PendingRows<AutopilotWrite>,
    goal_writes: PendingRows<GoalLogWrite>,
    engine_decisions: PendingRows<StoredEngineDecision>,
    provider_account_switches: PendingRows<StoredProviderAccountSwitch>,
    warming: PendingWarming,
    passes: PendingPasses,
    backfills: PendingBackfills,
    /// The backfills under way a batch at a time, the next to step first.
    backfilling: VecDeque<Backfilling>,
    warm_ledger: Option<CacheWarmLedger>,
    /// What the deleting writer and every later writer of this state
    /// directory in this process may recreate; ordinary stale saves cannot
    /// cross tombstones.
    deleted_sessions: Recreations,
    /// Sessions whose last write failed, so a sick disk warns once instead of
    /// once per frame.
    failing: Failing,
    workspace_tabs_errors: HashMap<PathBuf, SessionError>,
    size_warning_level: u32,
    /// Sessions already warned about approaching the load ceiling, so one that
    /// keeps growing says so once rather than once per save.
    session_size_warned: HashSet<SessionId>,
    wal_warning_active: bool,
    generation: Arc<AtomicU64>,
    permission_mutations: flume::Receiver<PermissionWrite>,
}

impl Writer {
    /// Tells whoever listens, or the log when nobody does, as for a writer
    /// shared by sessions without a screen.
    fn notify(&self, message: String) {
        let mut listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        listeners.retain(|listener| listener.send(message.clone()).is_ok());
        if listeners.is_empty() {
            warn!(message, "session writer notice");
        }
    }

    fn flush_permissions(&mut self) {
        for _ in 0..PERMISSION_QUEUE_CAPACITY {
            let Ok(PermissionWrite { prepared, done }) = self.permission_mutations.try_recv()
            else {
                break;
            };
            let result = self.commit_permission_mutation(&prepared);
            if result.is_ok() {
                self.generation.fetch_add(1, Ordering::Release);
            }
            let _ = done.send(result);
        }
    }

    fn commit_permission_mutation(
        &mut self,
        prepared: &PreparedPermissionMutation,
    ) -> Result<PermissionCommitReceipt, PermissionMutationError> {
        if prepared.persistent_only() {
            return SessionDatabase::open_state(&self.dir.for_class(StateClass::Persistent))?
                .commit_permission_mutation(prepared);
        }
        if prepared
            .expected()
            .iter()
            .any(|snapshot| snapshot.revision.owner == PermissionOwner::Persistent)
            && !permission_databases_shared(&self.dir)?
        {
            return Err(PermissionMutationError::DifferentDatabase);
        }
        if self.database.is_none() {
            self.database = Some(SessionDatabase::open(&self.dir)?);
        }
        self.database
            .as_ref()
            .ok_or_else(writer_gone)?
            .commit_permission_mutation(prepared)
    }

    fn forget(&mut self, id: SessionId) {
        self.cursors.remove(&id);
        lock(&self.failing).remove(&id);
    }

    /// Publishes that a session row moved, before the operation reports back:
    /// a caller that waits for its own write must never then read a
    /// generation that predates it.
    fn mark_changed(&self, result: &Result<(), SessionError>) {
        if result.is_ok() {
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Queued spend commits with the pass's first snapshot that saves, so the
    /// pair costs one commit. What no save carried returns to the front of its
    /// queue for [`Writer::flush_usage`].
    fn flush(&mut self, pending: &Pending, usage: &PendingUsage) -> Claimed {
        // Bound first: a `for` head temporary lives for the whole loop, so
        // iterating the guard directly would deadlock the re-insert below.
        let batch = mem::take(&mut *lock(pending));
        let mut claimed = Claimed {
            sessions: batch.len(),
            longest_wait: Duration::ZERO,
        };
        let mut riding = if self.usage_shares_database() && !batch.is_empty() {
            mem::take(&mut *usage.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            Vec::new()
        };
        for (id, entry) in batch {
            match entry {
                Entry::Save(mut save) => {
                    let waited = save.queued.elapsed();
                    claimed.longest_wait = claimed.longest_wait.max(waited);
                    if waited >= SLOW_WRITE_THRESHOLD {
                        warn!(
                            session_id = %id,
                            queue_ms = waited.as_millis(),
                            waiters = save.waiters.len(),
                            "session save waited in the writer queue"
                        );
                    }
                    let result = self.write_with_usage(&save.session, &mut riding);
                    self.mark_changed(&result);
                    self.report(id, &result);
                    // A waiter hears the failure and decides for itself; a
                    // save nobody waits on is retried, because `checkpoint`
                    // never resends an unchanged revision and a dropped
                    // snapshot would miss disk for good. A newer op wins; the
                    // shutdown flush is the last retry.
                    let retry = save.waiters.is_empty() && result.as_ref().is_err_and(retryable);
                    save.resolve(result);
                    if retry {
                        lock(pending).entry(id).or_insert(Entry::Save(save));
                    }
                }
                Entry::Delete(done) => {
                    let (session_result, recreation) = self.delete(id);
                    if session_result.is_ok() {
                        self.forget(id);
                        if let Some(recreation) = recreation {
                            self.keep_recreation(id, recreation);
                        }
                        self.checkpoint();
                    } else {
                        lock(&self.failing).insert(id);
                    }
                    self.mark_changed(&session_result);
                    done(session_result);
                }
            }
        }
        if !riding.is_empty() {
            let mut queued = usage.lock().unwrap_or_else(|e| e.into_inner());
            riding.append(&mut queued);
            *queued = riding;
        }
        claimed
    }

    /// Whether spend lands in the session database: an ephemeral run keeps
    /// its ledger in the persistent root instead.
    fn usage_shares_database(&self) -> bool {
        self.dir.for_class(StateClass::Persistent) == self.dir
    }

    fn flush_usage(&mut self, pending: &PendingUsage) {
        let mut turns = mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()));
        if turns.is_empty() {
            return;
        }
        let ledger = match &self.ledger {
            Some(ledger) => ledger,
            None => match UsageLedger::open(&self.dir) {
                Ok(ledger) => self.ledger.insert(ledger),
                Err(error) => {
                    warn!(%error, turns = turns.len(), "usage ledger unavailable; spend retained for retry");
                    pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .extend(turns);
                    return;
                }
            },
        };
        turns.retain(|usage| match ledger.record_at(&usage.turn, usage.enqueued_at) {
            Ok(()) => false,
            Err(error) => {
                warn!(%error, model = usage.turn.model, "usage ledger write failed; spend retained for retry");
                true
            }
        });
        if !turns.is_empty() {
            pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(turns);
        }
    }

    /// The session database for `decisions` rows, opened if it is not yet.
    /// `None`, with a warning, when it cannot be.
    fn decisions_database(&mut self, decisions: usize) -> Option<&SessionDatabase> {
        if decisions == 0 {
            return None;
        }
        if self.database.is_none() {
            match SessionDatabase::open(&self.dir) {
                Ok(database) => self.database = Some(database),
                Err(error) => {
                    warn!(%error, decisions, "session database unavailable; decisions dropped");
                    return None;
                }
            }
        }
        self.database.as_ref()
    }

    /// An entry that fails to write is dropped with a warning: the log
    /// mirrors what the transcript already showed, and a session that is gone
    /// would refuse it on every retry.
    fn write_autopilot(&mut self, writes: &[QueuedRow<AutopilotWrite>]) {
        let Some(database) = self.decisions_database(writes.len()) else {
            return;
        };
        for QueuedRow { session_id, row } in writes {
            let session_id = *session_id;
            match row {
                AutopilotWrite::Decision(decision) => {
                    if let Err(error) = database.insert_autopilot_decision(session_id, decision) {
                        warn!(%error, %session_id, seq = decision.seq, "autopilot decision write failed");
                    }
                }
                AutopilotWrite::Settle { seq, outcome } => {
                    match database.settle_autopilot_decision(session_id, *seq, outcome) {
                        Ok(true) => {}
                        Ok(false) => {
                            warn!(%session_id, seq, "settled an autopilot decision the log lacks");
                        }
                        Err(error) => {
                            warn!(%error, %session_id, seq, "autopilot decision outcome write failed");
                        }
                    }
                }
                AutopilotWrite::Engaged(engagement) => {
                    if let Err(error) = database.begin_autopilot_engagement(session_id, engagement)
                    {
                        warn!(%error, %session_id, engagement = engagement.engagement, "autopilot engagement write failed");
                    }
                }
                AutopilotWrite::Ended(engagement) => {
                    match database.end_autopilot_engagement(session_id, engagement) {
                        Ok(true) => {}
                        Ok(false) => {
                            warn!(%session_id, engagement = engagement.engagement, "ended an autopilot engagement the log lacks");
                        }
                        Err(error) => {
                            warn!(%error, %session_id, engagement = engagement.engagement, "autopilot engagement end write failed");
                        }
                    }
                }
            }
        }
    }

    /// Dropped with a warning on failure, for the reason autopilot's
    /// entries are.
    fn write_goal_log(&mut self, writes: &[QueuedRow<GoalLogWrite>]) {
        let Some(database) = self.decisions_database(writes.len()) else {
            return;
        };
        for QueuedRow { session_id, row } in writes {
            let session_id = *session_id;
            match row {
                GoalLogWrite::Begun(goal) => {
                    if let Err(error) = database.begin_goal(session_id, goal) {
                        warn!(%error, %session_id, goal = goal.goal, "goal write failed");
                    }
                }
                GoalLogWrite::Evaluated(evaluation) => {
                    if let Err(error) = database.insert_goal_evaluation(session_id, evaluation) {
                        warn!(%error, %session_id, seq = evaluation.seq, "goal evaluation write failed");
                    }
                }
                GoalLogWrite::Ended(goal) => match database.end_goal(session_id, goal) {
                    Ok(true) => {}
                    Ok(false) => {
                        warn!(%session_id, goal = goal.goal, "ended a goal the log lacks");
                    }
                    Err(error) => {
                        warn!(%error, %session_id, goal = goal.goal, "goal end write failed");
                    }
                },
            }
        }
    }

    /// Dropped with a warning on failure, for the reason autopilot's
    /// entries are.
    fn write_engine_decisions(&mut self, decisions: Vec<QueuedRow<StoredEngineDecision>>) {
        let Some(database) = self.decisions_database(decisions.len()) else {
            return;
        };
        for QueuedRow {
            session_id,
            row: decision,
        } in decisions
        {
            if let Err(error) = database.insert_engine_decisions(session_id, &[decision]) {
                warn!(%error, %session_id, "decision row write failed");
            }
        }
    }

    /// Dropped with a warning on failure, like decisions.
    fn write_provider_account_switches(
        &mut self,
        switches: Vec<QueuedRow<StoredProviderAccountSwitch>>,
    ) {
        let Some(database) = self.decisions_database(switches.len()) else {
            return;
        };
        for QueuedRow { session_id, row } in switches {
            if let Err(error) = database.insert_provider_account_switches(session_id, &[row]) {
                warn!(%error, %session_id, "provider account switch row write failed");
            }
        }
    }

    fn write_warming(&mut self) {
        let writes = mem::take(&mut *self.warming.lock().unwrap_or_else(|e| e.into_inner()));
        if writes.is_empty() {
            return;
        }
        let ledger = match &self.warm_ledger {
            Some(ledger) => ledger,
            None => match CacheWarmLedger::open(&self.dir) {
                Ok(ledger) => self.warm_ledger.insert(ledger),
                Err(error) => {
                    warn!(%error, writes = writes.len(), "cache-warming ledger unavailable");
                    return;
                }
            },
        };
        for write in writes {
            let written = match &write {
                WarmingWrite::Episode(episode) => ledger.record_episode(episode),
                WarmingWrite::Samples(samples) => ledger.record_samples(samples),
            };
            if let Err(error) = written {
                warn!(%error, "cache-warming record write failed");
            }
        }
    }

    /// One pass over everything queued. The tabs request is claimed before the
    /// snapshots are written, because `write_workspace_tabs` keeps only the ids
    /// the database still holds and the slot is emptied by the claim. Reading
    /// it afterwards let a delete queued ahead of the request land behind it,
    /// leaving a tab pointing at a session that was on its way out and no
    /// second request to correct it. Decisions are claimed first too: the
    /// save of the session row each one references was queued ahead of it, so
    /// that save is among the snapshots this pass writes before them.
    /// Autopilot's and the goal log's changes leave their queues only once
    /// written, for [`SessionWriter::unwritten_autopilot`] and
    /// [`SessionWriter::unwritten_goal_log`]. A pass that ran, or picked up a
    /// save that had waited, past [`SLOW_PASS_THRESHOLD`] logs its batch (the
    /// session operations plus log rows), its sessions, and how much of it
    /// was commits and checkpoints waiting on fsync.
    fn drain(&mut self, pending: &Pending, tabs: &PendingWorkspaceTabs, usage: &PendingUsage) {
        let started = Instant::now();
        take_sync_time();
        let passes = mem::take(&mut *self.passes.lock().unwrap_or_else(|e| e.into_inner()));
        let request = tabs.lock().unwrap_or_else(|e| e.into_inner()).take();
        let autopilot_writes = snapshot(&self.autopilot_writes);
        let goal_writes = snapshot(&self.goal_writes);
        let engine_decisions = claim(&self.engine_decisions);
        let provider_account_switches = claim(&self.provider_account_switches);
        let rows = autopilot_writes.len()
            + goal_writes.len()
            + engine_decisions.len()
            + provider_account_switches.len();
        let claimed = self.flush(pending, usage);
        self.write_autopilot(&autopilot_writes);
        drain_written(&self.autopilot_writes, autopilot_writes.len());
        self.write_goal_log(&goal_writes);
        drain_written(&self.goal_writes, goal_writes.len());
        self.write_engine_decisions(engine_decisions);
        self.write_provider_account_switches(provider_account_switches);
        self.flush_permissions();
        if let Some(request) = request {
            self.flush_workspace_tabs(request);
        }
        self.flush_usage(usage);
        self.write_warming();
        for pass in passes {
            match pass {
                Pass::Flushed(done) => {
                    let _ = done.send(Ok(()));
                }
                Pass::Settled(done) => {
                    let _ = done.send(self.settle(usage));
                }
                Pass::Shared(_) => {}
            }
        }
        let elapsed = started.elapsed();
        if elapsed >= SLOW_PASS_THRESHOLD || claimed.longest_wait >= SLOW_PASS_THRESHOLD {
            warn!(
                pass_ms = elapsed.as_millis(),
                queue_ms = claimed.longest_wait.as_millis(),
                fsync_ms = take_sync_time().as_millis(),
                batch = claimed.sessions + rows,
                sessions = claimed.sessions,
                "{SLOW_PASS}"
            );
        }
    }

    fn finish(
        &mut self,
        pending: &Pending,
        tabs: &PendingWorkspaceTabs,
        usage: &PendingUsage,
    ) -> Result<(), SessionError> {
        self.drain(pending, tabs, usage);
        let settled = self.settle(usage);
        if !lock(pending).is_empty() {
            return Err(StorageError::Io(io::Error::other(WRITER_DRAIN_FAILED)).into());
        }
        settled
    }

    /// Flushes the held rows and checkpoints the database after a pass, then
    /// reports whatever that pass left unwritten.
    fn settle(&mut self, usage: &PendingUsage) -> Result<(), SessionError> {
        let held = deferred::flush(&self.dir);
        let checkpoint = self
            .database
            .as_ref()
            .map_or(Ok(()), |database| database.checkpoint(false).map(|_| ()));
        if let Err(error) = &checkpoint {
            warn!(%error, "session database checkpoint failed while settling");
        }
        if !lock(&self.failing).is_empty() {
            return Err(StorageError::Io(io::Error::other(WRITER_DRAIN_FAILED)).into());
        }
        if !usage.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return Err(StorageError::Io(io::Error::other(USAGE_DRAIN_FAILED)).into());
        }
        if let Some((_, error)) = self.workspace_tabs_errors.drain().next() {
            return Err(error);
        }
        held.and(checkpoint)
    }

    fn flush_workspace_tabs(&mut self, request: WorkspaceTabsRequest) {
        let cwd = request.cwd.clone();
        if let Err(error) = self.write_workspace_tabs(request) {
            warn!(cwd = %cwd.display(), %error, "workspace tabs write failed");
            self.notify(format!("{WORKSPACE_TABS_SAVE_FAILED_PREFIX}: {error}"));
            self.workspace_tabs_errors.insert(cwd, error);
        } else {
            self.workspace_tabs_errors.remove(&cwd);
        }
    }

    fn write_workspace_tabs(
        &mut self,
        mut request: WorkspaceTabsRequest,
    ) -> Result<(), SessionError> {
        if self.dir.is_ephemeral() {
            return Ok(());
        }
        if self.database.is_none() {
            self.database = Some(SessionDatabase::open(&self.dir)?);
        }
        let cwd = workspace_tabs_path(&request.cwd)?;
        let mut existing = HashSet::new();
        for facts in self
            .database
            .as_ref()
            .expect("database initialized")
            .session_facts(None)?
        {
            if workspace_tabs_path(Path::new(&facts.cwd))? == cwd {
                existing.insert(facts.id);
            }
        }
        let mut seen = HashSet::new();
        request
            .tabs
            .open
            .retain(|id| existing.contains(id) && seen.insert(*id));
        request.tabs.focused = request
            .tabs
            .focused
            .filter(|id| request.tabs.open.contains(id));
        write_workspace_tabs(&self.dir, &cwd, &request.tabs)?;
        Ok(())
    }

    /// Takes the cursor a load handed over for this snapshot's lineage, unless
    /// this writer already saved that lineage itself. Without it the first save
    /// of a resumed session finds no cursor and falls back to rewriting every
    /// payload the session holds. A cursor kept from an earlier lineage gives
    /// way: another process may have saved the session after this one let go.
    fn adopt_seeded_cursor(&mut self, session: &StoredSession) {
        if self
            .cursors
            .get(&session.id)
            .is_some_and(|cursor| cursor.shares_lineage(session))
        {
            return;
        }
        let mut seeded = self
            .seeded_cursors
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if seeded
            .get(&session.id)
            .is_some_and(|cursor| cursor.shares_lineage(session))
            && let Some(cursor) = seeded.remove(&session.id)
        {
            self.cursors.insert(session.id, cursor);
        }
    }

    #[cfg(test)]
    fn write(&mut self, session: &StoredSession) -> Result<(), SessionError> {
        self.write_with_usage(session, &mut Vec::new())
    }

    /// Saves `session`, committing `usage` with it. The entries leave `usage`
    /// only once that commit carried them.
    fn write_with_usage(
        &mut self,
        session: &StoredSession,
        usage: &mut Vec<QueuedUsage>,
    ) -> Result<(), SessionError> {
        self.adopt_seeded_cursor(session);
        let ephemeral = self.dir.is_ephemeral();
        if self.database.is_none() {
            self.database = Some(SessionDatabase::open(&self.dir)?);
        }
        let database = self.database.as_mut().expect("database initialized");
        // A cursor only describes what its own lineage saved. One left from a
        // lineage this process released says nothing about a later load, so
        // that snapshot is checked against its own base instead.
        let cursor = self
            .cursors
            .get(&session.id)
            .filter(|cursor| cursor.shares_lineage(session));
        if let Some(cursor) = cursor
            && session
                .persisted_write_version()
                .is_none_or(|base| base < cursor.write_version())
        {
            // This queue is the serialization proof: a snapshot enqueued while
            // its predecessor was committing is causally newer, so it may adopt
            // that commit before the repository checks its frozen base.
            session.adopt_persisted_write_version(cursor.write_version());
        }
        let recreation = self
            .deleted_sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&session.id);
        let peer = PeerSession::lookup(session.id);
        // A recreation journals nothing, so the hub mail it holds settles on the next save.
        let journal = match (&recreation, &peer) {
            (None, Some(peer)) => peer.journal(session.messages()),
            _ => Vec::new(),
        };
        let saved = if let Some(recreation) = recreation {
            database.recreate(session, &recreation).inspect_err(|_| {
                self.deleted_sessions
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(session.id, recreation);
            })?
        } else {
            let entries: Vec<_> = usage
                .iter()
                .map(|queued| queued.turn.entry(queued.enqueued_at, ephemeral))
                .collect();
            // Borrow rather than remove: a retryable failure must retain the
            // latest committed cursor instead of falling back to a stale full write.
            let (saved, usage_written) =
                database.save_with_journal(session, cursor, &entries, &journal)?;
            match usage_written {
                Ok(()) => usage.clear(),
                Err(error) => {
                    warn!(%error, turns = usage.len(), "spend refused beside a session save; retried on its own");
                }
            }
            saved
        };
        if let Some(peer) = peer {
            peer.checkpoint(session.messages(), &journal);
        }
        let spans = unsaved_spans(session.id);
        if let Err(error) = database.insert_commission_spans(session.id, &spans) {
            warn!(%error, session = %session.id, markers = spans.len(), "commission markers not saved; retried on the next save");
            keep_unsaved_spans(session.id, spans);
        }
        self.report_session_growth(session.id, saved.logical_bytes());
        self.cursors.insert(session.id, saved);
        self.report_checkpoint_stall();
        self.report_storage_growth();
        Ok(())
    }

    /// Keeps `id`'s recreation beside those of the deleted sessions this process still leases.
    /// A session whose lease was let go is never saved again from here: its tab is gone.
    fn keep_recreation(&self, id: SessionId, recreation: SessionRecreation) {
        let leased = leased_here(&self.dir);
        let mut deleted = self
            .deleted_sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        deleted.retain(|kept, _| leased.contains(kept));
        deleted.insert(id, recreation);
    }

    fn delete(&mut self, id: SessionId) -> (Result<(), SessionError>, Option<SessionRecreation>) {
        if self.database.is_none() {
            match SessionDatabase::open(&self.dir) {
                Ok(database) => self.database = Some(database),
                Err(error) => return (Err(error), None),
            }
        }
        let database = self.database.as_mut().expect("database initialized");
        let stored = match database.write_version(id) {
            Ok(version) => version,
            Err(error) => return (Err(error), None),
        };
        // Deletes run under the session's lease, so a stored version past this
        // writer's cursor was committed by a process that has since let go. A
        // cursor past the stored version still conflicts: storage went back.
        let expected = self
            .cursors
            .get(&id)
            .map(SessionCursor::write_version)
            .max(stored);
        match StoredSession::delete_for_recreation(id, &self.dir, expected) {
            Ok(version) => (Ok(()), Some(version)),
            Err(SessionError::Storage(StorageError::NotFound(_))) => (Ok(()), None),
            Err(error) => (Err(error), None),
        }
    }

    fn report(&mut self, id: SessionId, result: &Result<(), impl std::fmt::Display>) {
        match result {
            Ok(()) => {
                if lock(&self.failing).remove(&id) {
                    self.notify(SAVE_RECOVERED.to_string());
                }
            }
            Err(e) => {
                warn!(error = %e, %id, "session write failed");
                if lock(&self.failing).insert(id) {
                    self.notify(format!("{SAVE_FAILED_PREFIX}: {e}"));
                }
            }
        }
    }

    fn checkpoint(&self) -> Option<CheckpointResult> {
        let database = self.database.as_ref()?;
        let started = Instant::now();
        let checkpointed = database.checkpoint(false);
        let elapsed = started.elapsed();
        if elapsed >= SLOW_WRITE_THRESHOLD {
            warn!(
                checkpoint_ms = elapsed.as_millis(),
                busy = checkpointed.as_ref().is_ok_and(|result| result.busy),
                "slow session database passive checkpoint"
            );
        }
        checkpointed
            .inspect_err(|error| warn!(%error, "session database passive checkpoint failed"))
            .ok()
    }

    /// Runs one batch of the next backfill under way, unless its session's
    /// lease was let go or the WAL holds more than a checkpoint catches up.
    /// Answers whether it ran one, so the thread asks again before it waits
    /// for a wake.
    fn backfill_step(&mut self) -> bool {
        for session_id in lock(&self.backfills).drain(..) {
            if !self
                .backfilling
                .iter()
                .any(|backfilling| backfilling.session_id() == session_id)
            {
                self.backfilling.push_back(Backfilling::new(session_id));
            }
        }
        let Some(mut backfilling) = self.backfilling.pop_front() else {
            return false;
        };
        let session_id = backfilling.session_id();
        if !is_leased_here(&self.dir, session_id) {
            return true;
        }
        if self.database.is_none() {
            match SessionDatabase::open(&self.dir) {
                Ok(database) => self.database = Some(database),
                Err(error) => {
                    warn!(%error, %session_id, "{BACKFILL_FAILED}");
                    return false;
                }
            }
        }
        let wal_full = self
            .database
            .as_ref()
            .is_some_and(|database| database.file_bytes().wal > WAL_RETENTION_LIMIT_BYTES);
        if wal_full
            && !self
                .checkpoint()
                .and_then(|checkpointed| checkpointed.frames)
                .is_some_and(|frames| frames.checkpointed >= frames.logged)
        {
            backfilling.setbacks += 1;
            self.set_back(backfilling, false);
            return false;
        }
        let database = self.database.as_mut().expect("database initialized");
        let started = Instant::now();
        match database.backfill_projections(&mut backfilling.run) {
            Ok(step) => {
                backfilling.add(&step, started.elapsed());
                if backfilling.run.is_finished() {
                    info!(
                        %session_id,
                        streams = backfilling.streams,
                        steps = backfilling.steps,
                        discarded = backfilling.discarded,
                        busy_ms = backfilling.busy.as_millis(),
                        elapsed_ms = backfilling.started.elapsed().as_millis(),
                        "{BACKFILL_DONE}"
                    );
                } else {
                    self.set_back(backfilling, step.discarded);
                }
            }
            Err(error) => warn!(%error, %session_id, "{BACKFILL_FAILED}"),
        }
        true
    }

    /// Keeps `backfilling` under way, behind the others once `behind`, until
    /// it has had too many setbacks.
    fn set_back(&mut self, backfilling: Backfilling, behind: bool) {
        if backfilling.setbacks >= BACKFILL_SETBACKS {
            info!(
                session_id = %backfilling.session_id(),
                steps = backfilling.steps,
                setbacks = backfilling.setbacks,
                "{BACKFILL_SET_ASIDE}"
            );
        } else if behind {
            self.backfilling.push_back(backfilling);
        } else {
            self.backfilling.push_front(backfilling);
        }
    }

    fn report_checkpoint_stall(&self) {
        if let Some(stall) = take_checkpoint_stall(&self.dir) {
            self.notify(match stall.frames {
                Some(frames) => format!("{CHECKPOINT_STALLED} ({} frames remain)", frames.logged),
                None => format!("{CHECKPOINT_STALLED} ({CHECKPOINT_LOCK_HELD})"),
            });
        }
    }

    fn report_storage_growth(&mut self) {
        let Some(database) = &self.database else {
            return;
        };
        let files = database.file_bytes();
        let total = files.database.saturating_add(files.wal);
        let threshold = STORAGE_WARNING_BYTES
            .checked_shl(self.size_warning_level)
            .unwrap_or(u64::MAX);
        if total >= threshold {
            self.notify(format!(
                "Session storage is {} MiB (database plus WAL)",
                mib(total)
            ));
            self.size_warning_level = self.size_warning_level.saturating_add(1);
        }
        if self.wal_outgrew_its_limit(files.wal) {
            self.notify(format!(
                "Session WAL is {} MiB, past the {} MiB a checkpoint trims to; a reader may be blocking them",
                mib(files.wal),
                mib(WAL_RETENTION_LIMIT_BYTES)
            ));
        }
    }

    /// Latches per session, and rearms only when a trim or a rewrite brings it
    /// back under the threshold, so a session that keeps growing warns once.
    fn report_session_growth(&mut self, id: SessionId, logical_bytes: usize) {
        let limit = eager_load_limit();
        let threshold = limit / 100 * SESSION_LOAD_WARNING_PERCENT;
        if logical_bytes < threshold {
            self.session_size_warned.remove(&id);
            return;
        }
        if !self.session_size_warned.insert(id) {
            return;
        }
        self.notify(format!(
            "Session is {} MiB. Past {} MiB the terminal UI cannot open it and forking it can fail. \
             Run `caudra storage trim {id}` or start a new session",
            mib(logical_bytes as u64),
            mib(limit as u64)
        ));
    }

    /// Latches, so one burst warns once. It clears at the retention limit
    /// rather than at half the alarm: `journal_size_limit` holds the file
    /// there, so a lower clearing point is never reached and the warning could
    /// never fire a second time.
    fn wal_outgrew_its_limit(&mut self, wal_bytes: u64) -> bool {
        if wal_bytes <= WAL_RETENTION_LIMIT_BYTES {
            self.wal_warning_active = false;
            return false;
        }
        if wal_bytes < WAL_WARNING_BYTES || self.wal_warning_active {
            return false;
        }
        self.wal_warning_active = true;
        true
    }
}

fn workspace_tabs_path(path: &Path) -> Result<PathBuf, StorageError> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(error.into()),
    }
}

fn mib(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

fn retryable(error: &SessionError) -> bool {
    !matches!(
        error,
        SessionError::AlreadyExists { .. }
            | SessionError::SessionInUse { .. }
            | SessionError::ConcurrentSessionWriter { .. }
            | SessionError::DeferredRows { .. }
            | SessionError::StaleUnreadRows { .. }
            | SessionError::UnsupportedSchemaVersion { .. }
            | SessionError::CorruptDatabaseValue { .. }
            | SessionError::LimitExceeded { .. }
            | SessionError::LoadBudgetExceeded { .. }
            | SessionError::VersionMismatch { .. }
            | SessionError::IdMismatch { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::control::ControlReply;
    use crate::stored_session::open_stored_session_selective_with_cursor;
    use caudra_providers::{Message, expand_message};
    use caudra_storage::autopilot::AutopilotEnd;
    use caudra_storage::engine_decisions::{StoredDecisionAnchor, StoredDecisionOutcome};
    use caudra_storage::goal_log::{
        GoalEnd, GoalEvaluationOutcome, StoredGoalEvaluation, StoredGoalRecord,
    };
    use caudra_storage::permission_state::mutation::{
        PermissionMutation, PermissionRecordIdentity, prepare_mutation,
    };
    use caudra_storage::permission_state::{
        PermissionArgumentConstraint, PermissionExecutorKind, PermissionLifetime,
        PermissionRuleRecord, PermissionSubject, StructuredPermissionEffect,
        StructuredPermissionRule,
    };
    use caudra_storage::sessions::{
        ProjectedRows, SessionLease, SessionRelocation, StoredTokenUsage,
    };
    use caudra_storage::usage_ledger::{BUCKET_SECONDS, LedgerPurpose, bucket_for};
    use jiff::civil::DateTime;
    use jiff::tz::TimeZone;
    use std::fmt::Debug;
    use tempfile::TempDir;
    use test_case::test_case;
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
    const UNUSED_SPAN: u64 = 1;
    const MESSAGE_FIELD: &str = "message";
    const QUEUE_MS_FIELD: &str = "queue_ms";
    const PASS_MS_FIELD: &str = "pass_ms";
    const FSYNC_MS_FIELD: &str = "fsync_ms";
    const BATCH_FIELD: &str = "batch";
    const SESSIONS_FIELD: &str = "sessions";
    const SLOW_PASS_UNREPORTED: &str =
        "a pass that picks up a save queued past the threshold must say what it did";
    const MODEL: &str = "test-model";
    const CWD: &str = "/tmp/writer";
    const RELOCATION_DESTINATION: &str = "/tmp/writer-relocated";
    const MSG_PREFIX: &str = "msg-";
    const NOTICE: &str = "session database is large";
    const RESUMED_MSG: &str = "resumed";
    const TOOL_ID: &str = "tool-1";
    const TOOL_TEXT: &str = "tool output";
    const PROVIDER: &str = "anthropic";
    const TURNS_ACCUMULATE: &str =
        "each turn must reach the sum; the ledger is money, not a snapshot";
    const SPEND_OUTLIVES: &str = "forgetting a session must not erase what it cost";
    const TITLE: &str = "renamed after reload";
    const ELSEWHERE_TITLE: &str = "carried on in another Caudra";
    const REOPENED_TITLE: &str = "saved after reopening";
    const GENERATION_LAGS: &str =
        "a change that has already reported back must be visible in the generation that follows it";
    const GENERATION_RAN_AHEAD: &str =
        "nothing reached disk, so nothing should ask a reader to look again";
    const WAL_AT_LIMIT_WARNED: &str =
        "a WAL at the size the retention limit keeps is the steady state, not an alarm";
    const WAL_GROWTH_SILENT: &str = "a WAL past the alarm must be announced";
    const WAL_WARNED_TWICE: &str = "one burst must warn once, not once per commit";
    const WAL_LATCH_STUCK: &str = "falling back to the retention limit must re-arm the warning";
    const SIZE_WARNED_TOO_EARLY: &str = "a session with room left to grow must stay quiet";
    const SIZE_GROWTH_SILENT: &str = "a session approaching the load ceiling must be announced";
    const SIZE_REMEDY_MISSING: &str = "the warning must name the session to trim";
    const SIZE_WARNED_TWICE: &str = "a growing session must warn once, not once per save";
    const SIZE_LATCH_STUCK: &str = "a trimmed session must be able to warn again";
    const WORKSPACE: &str = "workspace";
    const OTHER_WORKSPACE: &str = "other-workspace";
    const BLOCKED_PARENT: &str = "blocked-parent";
    const MONTH_START: &str = "2020-02-01T00:00:00";
    const PREVIOUS_MONTH: &str = "2020-01";
    const NEXT_MONTH: &str = "2020-02";
    const DECISION_KIND: &str = "permission";
    const DECISION_ACTION: &str = "allow";
    const DECISION_SUBJECT: &str = "bash";
    const DECISION_REASON: &str = "read-only listing";
    const ENGAGEMENT: u32 = 1;
    const ENGAGED_AT_MS: u64 = 1_000;
    const ENDED_AT_MS: u64 = 2_000;
    const ENGAGED_HISTORY_LEN: usize = 2;
    const ENDED_HISTORY_LEN: usize = 6;
    const CONTINUATIONS: u32 = 3;
    const HUMAN_ANSWER: &str = "allow once";
    const SETTLED_BEHIND_INSERT: &str =
        "a settle queued behind its decision must find the decision written";
    const ENGAGEMENT_LOGGED: &str = "an engagement's start and end must reach the log";
    const GOAL: u32 = 1;
    const GOAL_CONDITION: &str = "the suite is green";
    const GOAL_VERDICT: &str = "met";
    const GOAL_ENDED_BEHIND_START: &str =
        "a goal's end queued behind its start must find it written";
    const ENGINE_FEATURE: &str = "memory_search";
    const ENGINE_MODE: &str = "advise";
    const ENGINE_SUMMARY: &str = "3 notes ranked";
    const ENGINE_TOOL_ID: &str = "toolu_1";
    const CONTROL_ERROR_LOST: &str =
        "a save the runtime answered must reach its reader as the runtime's control error";
    const PASS_WAITERS: usize = 8;
    const STARTED_PASS_SHARED: &str = "a wait asked after the pass started waits for the next one";

    #[test_case(Some(ControlError::Reentrant), ControlError::Reentrant ; "a_refusal_keeps_its_control_error")]
    #[test_case(None, ControlError::Closed ; "a_reply_dropped_unanswered_reads_as_the_session_closing")]
    fn a_save_the_runtime_answered_reads_as_its_control_error(
        answer: Option<ControlError>,
        expected: ControlError,
    ) {
        let (reply, kept) = ControlReply::<()>::channel();
        let saved = SaveAcknowledgment::from(kept);
        match answer {
            Some(error) => reply.send(Err(error)),
            None => drop(reply),
        }

        let Ok(Err(SessionError::Storage(StorageError::Io(error)))) = saved.recv() else {
            panic!("{CONTROL_ERROR_LOST}");
        };
        let read = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<ControlError>());

        assert_eq!(
            read.map(ToString::to_string),
            Some(expected.to_string()),
            "{CONTROL_ERROR_LOST}"
        );
    }

    fn push_history_message(session: &mut StoredSession, message: Message) {
        for item in expand_message(&message, session.messages().last().map(|item| item.id)) {
            session.push_message(item);
        }
    }

    fn conversation_permission() -> PermissionRuleRecord {
        PermissionRuleRecord::conversation(StructuredPermissionRule {
            subject: PermissionSubject::Native {
                owner: "workcell".into(),
                contract: "file.read.v1".into(),
            },
            executor: PermissionExecutorKind::Native,
            resources: Vec::new(),
            arguments: PermissionArgumentConstraint::Unconstrained,
            lifetime: PermissionLifetime::Conversation,
            effect: StructuredPermissionEffect::Allow,
            family: None,
        })
        .unwrap()
    }

    #[test]
    fn permission_lane_survives_snapshot_coalescing_and_acknowledges_durability() {
        let (_temp, dir) = state_dir();
        let (writer, _warnings) = writer(&dir);
        let mut session = StoredSession::new(MODEL, CWD);
        push_history_message(&mut session, user_message(0));
        writer.save_sync(Arc::new(session.clone())).unwrap();
        let database = SessionDatabase::open_state(&dir).unwrap();
        let owner = PermissionOwner::Conversation(session.id);
        let expected = database.permission_snapshot(owner.clone()).unwrap();
        let original = conversation_permission();
        let first = prepare_mutation(
            vec![expected.clone()],
            PermissionMutation::Create {
                destination: owner.clone(),
                records: Box::new([original.clone()]),
            },
        )
        .unwrap();
        let second = prepare_mutation(
            vec![expected],
            PermissionMutation::Create {
                destination: owner.clone(),
                records: Box::new([conversation_permission()]),
            },
        )
        .unwrap();
        let release = pause_writer(&writer);
        let first_result = writer.submit_permission_mutation(first.clone()).unwrap();
        let second_result = writer.submit_permission_mutation(second).unwrap();
        push_history_message(&mut session, user_message(1));
        writer.send(Arc::new(session.clone()));
        push_history_message(&mut session, user_message(2));
        writer.send(Arc::new(session.clone()));
        release.send(()).unwrap();
        let receipt = first_result.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
        assert!(matches!(
            second_result.recv_timeout(DRAIN_TIMEOUT).unwrap(),
            Err(PermissionMutationError::Conflict { .. })
        ));
        assert_eq!(
            database.permission_receipt(first.operation_id()).unwrap(),
            Some(receipt)
        );
        writer.save_sync(Arc::new(session.clone())).unwrap();
        let loaded: StoredSession = database.load(session.id).unwrap();
        assert_eq!(message_texts(&loaded), message_texts(&session));
        assert_eq!(loaded.meta.structured_permission_rules, vec![original]);
        push_history_message(&mut session, user_message(3));
        writer.save_sync(Arc::new(session.clone())).unwrap();
        let loaded: StoredSession = database.load(session.id).unwrap();
        assert_eq!(loaded.meta.structured_permission_rules.len(), 1);
        assert_eq!(message_texts(&loaded), message_texts(&session));
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
    }

    #[test]
    fn permission_lane_is_bounded_and_lost_ack_is_queryable() {
        let (_temp, dir) = state_dir();
        let (writer, _warnings) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        writer.save_sync(Arc::clone(&session)).unwrap();
        let database = SessionDatabase::open_state(&dir).unwrap();
        let owner = PermissionOwner::Conversation(session.id);
        let prepared = prepare_mutation(
            vec![database.permission_snapshot(owner.clone()).unwrap()],
            PermissionMutation::Create {
                destination: owner.clone(),
                records: Box::new([conversation_permission()]),
            },
        )
        .unwrap();
        let release = pause_writer(&writer);
        let mut results = Vec::new();
        for _ in 0..PERMISSION_QUEUE_CAPACITY {
            results.push(writer.submit_permission_mutation(prepared.clone()).unwrap());
        }
        let full = writer
            .submit_permission_mutation(prepared.clone())
            .unwrap_err();
        let PermissionMutationError::Session(error) = full else {
            panic!("{full}")
        };
        assert_writer_error(error, io::ErrorKind::WouldBlock, PERMISSION_QUEUE_FULL);
        drop(results.remove(0));
        release.send(()).unwrap();
        for result in results {
            result.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
        }
        assert!(
            database
                .permission_receipt(prepared.operation_id())
                .unwrap()
                .is_some()
        );
        assert_eq!(
            database.permission_snapshot(owner).unwrap().records.len(),
            1
        );
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
    }

    #[test]
    fn permission_coordinator_does_not_keep_a_shutdown_writer_alive() {
        let (_temp, dir) = state_dir();
        let (writer, _warnings) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        writer.save_sync(Arc::clone(&session)).unwrap();
        let coordinator = writer.permission_mutation_writer();
        let database = SessionDatabase::open_state(&dir).unwrap();
        let owner = PermissionOwner::Conversation(session.id);
        let prepared = prepare_mutation(
            vec![database.permission_snapshot(owner.clone()).unwrap()],
            PermissionMutation::Create {
                destination: owner,
                records: Box::new([conversation_permission()]),
            },
        )
        .unwrap();
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
        let error = coordinator.submit(prepared.clone()).unwrap_err();
        let PermissionMutationError::Session(error) = error else {
            panic!("{error}")
        };
        assert_writer_error(error, io::ErrorKind::Other, WRITER_UNAVAILABLE);
        assert!(
            database
                .permission_receipt(prepared.operation_id())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn queued_permission_mutation_reports_conflict_when_its_session_is_deleted() {
        let (_temp, dir) = state_dir();
        let (warnings, _warnings) = flume::unbounded();
        let mut writer = bare_writer(&dir, warnings);
        let session = StoredSession::new(MODEL, CWD);
        writer.write(&session).unwrap();
        let database = SessionDatabase::open_state(&dir).unwrap();
        let owner = PermissionOwner::Conversation(session.id);
        let prepared = prepare_mutation(
            vec![database.permission_snapshot(owner.clone()).unwrap()],
            PermissionMutation::Create {
                destination: owner.clone(),
                records: Box::new([conversation_permission()]),
            },
        )
        .unwrap();
        let (mutations, commands) = flume::bounded(PERMISSION_QUEUE_CAPACITY);
        writer.permission_mutations = commands;
        let (done, acknowledgment) = flume::bounded(1);
        assert!(
            mutations
                .send(PermissionWrite {
                    prepared: prepared.clone(),
                    done,
                })
                .is_ok()
        );
        let (deleted, deletion) = flume::bounded(1);
        let pending: Pending = Arc::default();
        lock(&pending).insert(
            session.id,
            Entry::Delete(Box::new(move |result| {
                deleted.send(result).unwrap();
            })),
        );
        writer.drain(&pending, &Arc::default(), &Arc::default());
        deletion.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
        assert!(matches!(
            acknowledgment.recv_timeout(DRAIN_TIMEOUT).unwrap(),
            Err(PermissionMutationError::Conflict { .. })
        ));
        assert!(
            !database
                .permission_snapshot(owner)
                .unwrap()
                .revision
                .row_present
        );
        assert!(
            database
                .permission_receipt(prepared.operation_id())
                .unwrap()
                .is_none()
        );
        writer
            .finish(&pending, &Arc::default(), &Arc::default())
            .unwrap();
    }

    #[test]
    fn historical_permission_acknowledgment_does_not_recreate_a_deleted_session() {
        let (_temp, dir) = state_dir();
        let (writer, _warnings) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        writer.save_sync(Arc::clone(&session)).unwrap();
        let database = SessionDatabase::open_state(&dir).unwrap();
        let owner = PermissionOwner::Conversation(session.id);
        let prepared = prepare_mutation(
            vec![database.permission_snapshot(owner.clone()).unwrap()],
            PermissionMutation::Create {
                destination: owner.clone(),
                records: Box::new([conversation_permission()]),
            },
        )
        .unwrap();
        let receipt = writer
            .submit_permission_mutation(prepared.clone())
            .unwrap()
            .recv_timeout(DRAIN_TIMEOUT)
            .unwrap()
            .unwrap();
        writer.delete_sync(session.id).unwrap();
        let before = database.permission_snapshot(owner.clone()).unwrap();
        let generation = database.permission_generation().unwrap();
        assert_eq!(
            writer
                .submit_permission_mutation(prepared)
                .unwrap()
                .recv_timeout(DRAIN_TIMEOUT)
                .unwrap()
                .unwrap(),
            receipt
        );
        assert_eq!(database.permission_generation().unwrap(), generation);
        assert_eq!(database.permission_snapshot(owner).unwrap(), before);
        assert!(!before.revision.row_present);
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
    }

    #[test]
    fn permission_revocation_survives_writer_delete_and_stale_recreation() {
        let (_temp, dir) = state_dir();
        let (writer, _warnings) = writer(&dir);
        let mut session = StoredSession::new(MODEL, CWD);
        push_history_message(&mut session, user_message(0));
        writer.save_sync(Arc::new(session.clone())).unwrap();
        let database = SessionDatabase::open_state(&dir).unwrap();
        let owner = PermissionOwner::Conversation(session.id);
        let original = conversation_permission();
        let approval = prepare_mutation(
            vec![database.permission_snapshot(owner.clone()).unwrap()],
            PermissionMutation::Create {
                destination: owner.clone(),
                records: Box::new([original.clone()]),
            },
        )
        .unwrap();
        writer
            .submit_permission_mutation(approval)
            .unwrap()
            .recv_timeout(DRAIN_TIMEOUT)
            .unwrap()
            .unwrap();
        let approved = database.permission_snapshot(owner.clone()).unwrap();
        approved
            .apply_to_meta(session.id, &mut session.meta)
            .unwrap();
        let revoke = prepare_mutation(
            vec![approved],
            PermissionMutation::Revoke {
                source: PermissionRecordIdentity {
                    owner: owner.clone(),
                    record_id: original.id,
                },
            },
        )
        .unwrap();
        writer
            .submit_permission_mutation(revoke)
            .unwrap()
            .recv_timeout(DRAIN_TIMEOUT)
            .unwrap()
            .unwrap();
        let revoked = database.permission_snapshot(owner.clone()).unwrap();
        writer.delete_sync(session.id).unwrap();
        push_history_message(&mut session, user_message(1));
        writer.save_sync(Arc::new(session.clone())).unwrap();
        let current = database.permission_snapshot(owner).unwrap();
        assert_eq!(current.records, revoked.records);
        assert!(current.records.iter().all(|record| !record.is_active()));
        assert_ne!(current.revision.lineage, revoked.revision.lineage);
        assert!(current.revision.generation > revoked.revision.generation);
        let loaded: StoredSession = database.load(session.id).unwrap();
        assert_eq!(message_texts(&loaded), message_texts(&session));
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
    }

    fn state_dir() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    /// A writer driven directly, with no thread behind it, so a test can
    /// step one flush at a time.
    fn bare_writer(dir: &StateDir, warn_tx: flume::Sender<String>) -> Writer {
        Writer {
            dir: dir.clone(),
            listeners: Arc::new(Mutex::new(vec![warn_tx])),
            database: None,
            ledger: None,
            cursors: HashMap::new(),
            seeded_cursors: Arc::default(),
            autopilot_writes: Arc::default(),
            goal_writes: Arc::default(),
            engine_decisions: Arc::default(),
            provider_account_switches: Arc::default(),
            warming: Arc::default(),
            passes: Arc::default(),
            backfills: Arc::default(),
            backfilling: VecDeque::new(),
            warm_ledger: None,
            deleted_sessions: Arc::default(),
            failing: Arc::default(),
            workspace_tabs_errors: HashMap::new(),
            size_warning_level: 0,
            session_size_warned: HashSet::new(),
            wal_warning_active: false,
            generation: Arc::default(),
            permission_mutations: flume::bounded(PERMISSION_QUEUE_CAPACITY).1,
        }
    }

    #[cfg(debug_assertions)]
    #[test_case(true ; "while_its_session_is_leased")]
    #[test_case(false ; "once_its_lease_was_let_go")]
    fn a_queued_backfill_fills_in_a_record_a_batch_at_a_time_and_then_rests(leased: bool) {
        const BACKFILL_STEP_LIMIT: usize = 16;
        const BACKFILL_FILLS: &str =
            "the writer's backfill must fill in what a leased record lacks, and only that";
        const TASK: &str = "task-call";
        let (_temp, dir) = state_dir();
        let mut session = StoredSession::new(MODEL, CWD);
        let lease = leased.then(|| SessionLease::acquire(&dir, session.id).unwrap());
        push_history_message(&mut session, user_message(0));
        session.set_subagent_history(TASK.into(), session.messages().to_vec(), None);
        session.save(&dir).unwrap();
        SessionDatabase::open_state(&dir)
            .unwrap()
            .forget_projections(session.id)
            .unwrap();
        let unfilled = || {
            open_stored_session_selective_with_cursor(session.id, &dir, |_, _| {
                ProjectedRows::default()
            })
            .unwrap()
            .unfilled
        };
        assert!(unfilled(), "{BACKFILL_FILLS}");
        let mut writer = bare_writer(&dir, flume::unbounded().0);
        lock(&writer.backfills).push_back(session.id);

        let steps = (0..BACKFILL_STEP_LIMIT)
            .take_while(|_| writer.backfill_step())
            .count();

        assert!(
            (1..BACKFILL_STEP_LIMIT).contains(&steps),
            "{BACKFILL_FILLS}"
        );
        assert_eq!(unfilled(), !leased, "{BACKFILL_FILLS}");
        assert!(writer.backfilling.is_empty() && lock(&writer.backfills).is_empty());
        drop(lease);
    }

    fn writer(dir: &StateDir) -> (SessionWriter, flume::Receiver<String>) {
        let (warn_tx, warn_rx) = flume::unbounded();
        (SessionWriter::new(dir.clone(), warn_tx), warn_rx)
    }

    fn message_texts(session: &StoredSession) -> Vec<String> {
        caudra_providers::project_messages(session.messages())
            .unwrap()
            .iter()
            .map(|m| m.user_text().unwrap_or_default().to_string())
            .collect()
    }

    fn msg_text(n: usize) -> String {
        format!("{MSG_PREFIX}{n}")
    }

    fn user_message(n: usize) -> caudra_providers::Message {
        caudra_providers::Message::user(msg_text(n))
    }

    fn block_session_database(dir: &StateDir) {
        std::fs::create_dir(dir.path().join(SESSIONS_DB_FILE)).unwrap();
    }

    fn pause_writer(writer: &SessionWriter) -> flume::Sender<()> {
        let (entered_tx, entered_rx) = flume::bounded(1);
        let (release_tx, release_rx) = flume::bounded(1);
        writer.delete(SessionId::generate(), move |result| {
            result.unwrap();
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(DRAIN_TIMEOUT).unwrap();
        });
        entered_rx.recv_timeout(DRAIN_TIMEOUT).unwrap();
        release_tx
    }

    fn assert_writer_error(error: SessionError, kind: io::ErrorKind, message: &str) {
        let SessionError::Storage(StorageError::Io(error)) = error else {
            panic!("unexpected writer error: {error}");
        };
        assert_eq!(error.kind(), kind);
        assert_eq!(error.to_string(), message);
    }

    #[test]
    fn save_sync_timeout_does_not_cancel_the_write() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let release = pause_writer(&writer);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let id = session.id;

        let error = writer
            .save_sync_timeout(session, Duration::ZERO)
            .unwrap_err();

        assert_writer_error(error, io::ErrorKind::TimedOut, WRITER_TIMEOUT);
        assert!(matches!(
            lock(&writer.pending).get(&id),
            Some(Entry::Save(save)) if !save.waiters.is_empty()
        ));
        release.send(()).unwrap();
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
        assert!(StoredSession::load(id, &dir).is_ok());
    }

    #[test]
    fn a_superseded_waiter_hears_the_newer_commit() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let release = pause_writer(&writer);
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        let first = writer.save_acked(Arc::new(session.clone()));
        session.set_title(TITLE.into());
        writer.send(Arc::new(session));

        assert!(first.try_recv().is_err());
        release.send(()).unwrap();
        first.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
        assert_eq!(StoredSession::load(id, &dir).unwrap().title, TITLE);
    }

    #[test_case(false; "legacy_save")]
    #[test_case(true; "timed_save")]
    fn disconnected_save_resolves_its_callback(timed: bool) {
        let (_tmp, dir) = state_dir();
        let (mut writer, _warn_rx) = writer(&dir);
        let release = pause_writer(&writer);
        let (wake, wake_rx) = flume::bounded(1);
        drop(wake_rx);
        writer.wake = Arc::new(wake);
        let session = Arc::new(StoredSession::new(MODEL, CWD));

        let error = if timed {
            writer.save_sync_timeout(session, DRAIN_TIMEOUT)
        } else {
            writer.save_sync(session)
        }
        .unwrap_err();

        assert_writer_error(error, io::ErrorKind::Other, WRITER_UNAVAILABLE);
        assert!(lock(&writer.pending).is_empty());
        release.send(()).unwrap();
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
    }

    #[test]
    fn checked_shutdown_times_out_without_claiming_the_writer_stopped() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let release = pause_writer(&writer);
        let done_rx = writer.done_rx.clone();

        let error = writer.shutdown_checked(Duration::ZERO).unwrap_err();

        assert_writer_error(error, io::ErrorKind::TimedOut, WRITER_TIMEOUT);
        release.send(()).unwrap();
        done_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
    }

    #[test]
    fn checked_shutdown_rejects_a_disconnected_completion_channel() {
        let (_tmp, dir) = state_dir();
        let (mut writer, _warn_rx) = writer(&dir);
        let done_rx = writer.done_rx.clone();
        let (done_tx, disconnected_rx) = flume::bounded(1);
        drop(done_tx);
        writer.done_rx = disconnected_rx;

        let error = writer.shutdown_checked(DRAIN_TIMEOUT).unwrap_err();

        assert_writer_error(error, io::ErrorKind::Other, WRITER_UNAVAILABLE);
        done_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
    }

    #[test_case(false; "pending_retryable_save")]
    #[test_case(true; "failed_save_without_pending_retry")]
    fn checked_shutdown_reports_session_persistence_failure(synchronous: bool) {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (writer, _warn_rx) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let pending = Arc::clone(&writer.pending);
        let (done_tx, done_rx) = flume::bounded(1);
        let entry = Entry::save(Arc::clone(&session), synchronous.then_some(done_tx));
        lock(&pending).insert(session.id, entry);

        let error = writer.shutdown_checked(DRAIN_TIMEOUT).unwrap_err();

        assert_writer_error(error, io::ErrorKind::Other, WRITER_DRAIN_FAILED);
        assert_eq!(lock(&pending).is_empty(), synchronous);
        if synchronous {
            assert!(done_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().is_err());
        }
        assert_eq!(Arc::strong_count(&pending), 1);
    }

    #[test]
    fn checked_shutdown_resolves_failed_delete_callbacks() {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (writer, _warn_rx) = writer(&dir);
        let (done_tx, done_rx) = flume::bounded(1);
        lock(&writer.pending).insert(
            SessionId::generate(),
            Entry::Delete(Box::new(move |result| done_tx.send(result).unwrap())),
        );

        let error = writer.shutdown_checked(DRAIN_TIMEOUT).unwrap_err();

        assert_writer_error(error, io::ErrorKind::Other, WRITER_DRAIN_FAILED);
        assert!(done_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().is_err());
        assert!(done_rx.try_recv().is_err());
    }

    #[test_case(false; "final_tab_write")]
    #[test_case(true; "earlier_tab_failure")]
    fn checked_shutdown_reports_workspace_tabs_failure(before_shutdown: bool) {
        let (tmp, dir) = state_dir();
        let (writer, warn_rx) = writer(&dir);
        let parent = tmp.path().join(BLOCKED_PARENT);
        fs::write(&parent, []).unwrap();
        let cwd = parent.join(WORKSPACE);
        if before_shutdown {
            writer.persist_workspace_tabs(cwd, WorkspaceTabs::default());
            let warning = warn_rx.recv_timeout(DRAIN_TIMEOUT).unwrap();
            assert!(warning.starts_with(WORKSPACE_TABS_SAVE_FAILED_PREFIX));
        } else {
            *writer.workspace_tabs.lock().unwrap() = Some(WorkspaceTabsRequest {
                cwd,
                tabs: WorkspaceTabs::default(),
            });
        }

        let error = writer.shutdown_checked(DRAIN_TIMEOUT).unwrap_err();

        assert!(matches!(
            error,
            SessionError::Storage(StorageError::Io(error)) if error.kind() == io::ErrorKind::NotADirectory
        ));
    }

    #[test_case(false; "pending_retryable_save")]
    #[test_case(true; "failed_save_without_pending_retry")]
    fn settle_reports_session_persistence_failure_and_keeps_running(synchronous: bool) {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (writer, _warn_rx) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let (done_tx, done_rx) = flume::bounded(1);
        let entry = Entry::save(Arc::clone(&session), synchronous.then_some(done_tx));
        lock(&writer.pending).insert(session.id, entry);

        let error = writer.settle(DRAIN_TIMEOUT).unwrap_err();

        assert_writer_error(error, io::ErrorKind::Other, WRITER_DRAIN_FAILED);
        if synchronous {
            assert!(done_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().is_err());
        }
        writer
            .flushed()
            .recv_timeout(DRAIN_TIMEOUT)
            .unwrap()
            .unwrap();
        assert!(writer.done_rx.is_empty());
    }

    /// However many wait for the next pass, the writer holds one notice for them, and waiters
    /// that give up leave nothing behind it.
    #[test]
    fn waiters_for_one_pass_share_the_notice_it_gives() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let pause = writer.pause();
        let notice = writer.pass_notice();
        let gave_up: Vec<_> = (0..PASS_WAITERS).map(|_| writer.pass_notice()).collect();

        assert!(gave_up.iter().all(|other| Arc::ptr_eq(other, &notice)));
        drop(gave_up);
        assert_eq!(writer.passes_waiting(), 1);
        drop(pause);
        smol::block_on(notice.given());
        assert!(
            !Arc::ptr_eq(&writer.pass_notice(), &notice),
            "{STARTED_PASS_SHARED}"
        );
    }

    #[test]
    fn settle_reports_a_workspace_tabs_failure_once() {
        let (tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let parent = tmp.path().join(BLOCKED_PARENT);
        fs::write(&parent, []).unwrap();
        writer.persist_workspace_tabs(parent.join(WORKSPACE), WorkspaceTabs::default());

        let error = writer.settle(DRAIN_TIMEOUT).unwrap_err();

        assert!(matches!(
            error,
            SessionError::Storage(StorageError::Io(error)) if error.kind() == io::ErrorKind::NotADirectory
        ));
        writer.settle(DRAIN_TIMEOUT).unwrap();
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
    }

    #[test]
    fn settle_times_out_without_stopping_the_writer() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let release = pause_writer(&writer);

        let error = writer.settle(Duration::ZERO).unwrap_err();

        assert_writer_error(error, io::ErrorKind::TimedOut, WRITER_TIMEOUT);
        release.send(()).unwrap();
        writer.settle(DRAIN_TIMEOUT).unwrap();
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
    }

    #[test]
    fn notices_reach_every_listener_still_listening() {
        let (_tmp, dir) = state_dir();
        let (first_tx, first) = flume::unbounded();
        let writer = bare_writer(&dir, first_tx);
        let (second_tx, second) = flume::unbounded();
        let (gone_tx, gone) = flume::unbounded();
        drop(gone);
        writer
            .listeners
            .lock()
            .unwrap()
            .extend([second_tx, gone_tx]);

        writer.notify(NOTICE.into());

        assert_eq!(first.try_recv().unwrap(), NOTICE);
        assert_eq!(second.try_recv().unwrap(), NOTICE);
        assert_eq!(writer.listeners.lock().unwrap().len(), 2);
    }

    #[test]
    fn one_writer_serves_a_state_dir() {
        let (_tmp, dir) = state_dir();
        let (_other_tmp, other) = state_dir();
        let writer = SessionWriter::shared(&dir);

        assert!(Arc::ptr_eq(&writer, &SessionWriter::shared(&dir)));
        assert!(!Arc::ptr_eq(&writer, &SessionWriter::shared(&other)));
    }

    #[test_case(false; "same_workspace_recovers")]
    #[test_case(true; "other_workspace_does_not_clear_failure")]
    fn workspace_tabs_failure_clears_only_after_that_workspace_is_saved(other_workspace: bool) {
        let (tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let parent = tmp.path().join(BLOCKED_PARENT);
        fs::write(&parent, []).unwrap();
        let cwd = parent.join(WORKSPACE);
        writer.flush_workspace_tabs(WorkspaceTabsRequest {
            cwd: cwd.clone(),
            tabs: WorkspaceTabs::default(),
        });
        let saved_cwd = if other_workspace {
            tmp.path().join(OTHER_WORKSPACE)
        } else {
            cwd
        };
        fs::remove_file(&parent).unwrap();
        fs::create_dir_all(&saved_cwd).unwrap();
        writer.flush_workspace_tabs(WorkspaceTabsRequest {
            cwd: saved_cwd,
            tabs: WorkspaceTabs::default(),
        });

        let result = writer.finish(&Arc::default(), &Arc::default(), &Arc::default());

        assert_eq!(result.is_err(), other_workspace);
    }

    #[test]
    fn checked_shutdown_drains_callbacks_and_tabs_and_joins_the_writer() {
        let (tmp, dir) = state_dir();
        let cwd = tmp.path().join(WORKSPACE);
        fs::create_dir(&cwd).unwrap();
        let (writer, _warn_rx) = writer(&dir);
        let release = pause_writer(&writer);
        let pending = Arc::clone(&writer.pending);
        let tabs = Arc::clone(&writer.workspace_tabs);
        let session = Arc::new(StoredSession::new(MODEL, &cwd.to_string_lossy()));
        let id = session.id;
        let (save_tx, save_rx) = flume::bounded(1);
        let (delete_tx, delete_rx) = flume::bounded(1);
        lock(&pending).insert(id, Entry::save(session, Some(save_tx)));
        lock(&pending).insert(
            SessionId::generate(),
            Entry::Delete(Box::new(move |result| delete_tx.send(result).unwrap())),
        );
        let expected_tabs = WorkspaceTabs {
            open: vec![id],
            focused: Some(id),
        };
        *tabs.lock().unwrap() = Some(WorkspaceTabsRequest {
            cwd: cwd.clone(),
            tabs: expected_tabs.clone(),
        });
        release.send(()).unwrap();

        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();

        save_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
        delete_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
        assert!(StoredSession::load(id, &dir).is_ok());
        assert_eq!(
            caudra_storage::state::read_workspace_tabs(&dir, &cwd).unwrap(),
            Some(expected_tabs)
        );
        assert!(lock(&pending).is_empty());
        assert!(tabs.lock().unwrap().is_none());
        assert_eq!(Arc::strong_count(&pending), 1);
        assert_eq!(Arc::strong_count(&tabs), 1);
    }

    /// A caller that waited for its own delete then read the generation used
    /// to be able to see the value from before it, and treat a store it had
    /// just changed as unchanged.
    #[test]
    fn a_completed_change_is_never_older_than_the_generation_it_reports() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        let empty = writer.generation();

        writer.save_sync(Arc::new(session)).unwrap();
        let saved = writer.generation();
        writer.delete_sync(id).unwrap();
        let deleted = writer.generation();

        assert!(saved > empty, "{GENERATION_LAGS}");
        assert!(deleted > saved, "{GENERATION_LAGS}");
    }

    /// A write that is going to be retried has changed nothing yet, and a
    /// view that re-queries the store on every attempt would spend a disk
    /// read per failure to find the same rows.
    #[test]
    fn a_failed_write_leaves_the_generation_where_it_was() {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (writer, _warn_rx) = writer(&dir);
        let before = writer.generation();

        writer
            .save_sync(Arc::new(StoredSession::new(MODEL, CWD)))
            .unwrap_err();

        assert_eq!(writer.generation(), before, "{GENERATION_RAN_AHEAD}");
    }

    /// Snapshots must coalesce per session id, not into one `latest` slot:
    /// two racing sessions used to silently drop one.
    #[test]
    fn shutdown_drains_newest_snapshot_of_every_session() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let a = StoredSession::new("test-model", "/tmp/a");
        let mut b = StoredSession::new("test-model", "/tmp/b");
        let (a_id, b_id) = (a.id, b.id);
        writer.send(Arc::new(a));
        writer.send(Arc::new(b.clone()));
        b.set_title("renamed".into());
        writer.send(Arc::new(b));
        writer.shutdown(DRAIN_TIMEOUT);

        assert!(StoredSession::load(a_id, &dir).is_ok());
        assert_eq!(StoredSession::load(b_id, &dir).unwrap().title, "renamed");
    }

    fn decision(seq: u64) -> StoredAutopilotDecision {
        StoredAutopilotDecision {
            seq,
            at_ms: seq,
            kind: DECISION_KIND.into(),
            action: Some(DECISION_ACTION.into()),
            subject: DECISION_SUBJECT.into(),
            reason: DECISION_REASON.into(),
            agent: None,
            tool_use_id: None,
            history_len: 0,
            model: None,
            usage: None,
            cost: None,
            engagement: None,
            item: None,
            payload: None,
            outcome: None,
        }
    }

    fn engagement(ended: bool) -> StoredAutopilotEngagement {
        StoredAutopilotEngagement {
            engagement: ENGAGEMENT,
            engaged_at_ms: ENGAGED_AT_MS,
            engaged_history_len: ENGAGED_HISTORY_LEN,
            goal: None,
            owns_goal: false,
            ended_at_ms: ended.then_some(ENDED_AT_MS),
            ended_history_len: ended.then_some(ENDED_HISTORY_LEN),
            end: ended.then_some(AutopilotEnd::GoalMet),
            continuations: if ended { CONTINUATIONS } else { 0 },
            cost_usd: 0.0,
            subscription_cost_usd: 0.0,
            elapsed_ms: 0,
            retries: 0,
        }
    }

    #[test_case(true; "after_the_session_save_queued_ahead_of_them")]
    #[test_case(false; "dropped_without_a_session_row")]
    fn autopilot_decisions_are_logged_in_order(saved: bool) {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        if saved {
            writer.send(Arc::new(session));
        }
        let logged = [decision(0), decision(1)];
        for decision in &logged {
            writer.record_autopilot(id, AutopilotWrite::Decision(Box::new(decision.clone())));
        }
        writer.shutdown(DRAIN_TIMEOUT);

        let stored = SessionDatabase::open(&dir)
            .unwrap()
            .load_autopilot_decisions(id)
            .unwrap();
        let expected: &[StoredAutopilotDecision] = if saved { &logged } else { &[] };
        assert_eq!(stored, expected);
    }

    /// One drain takes the whole queue, so the order the App queued in is
    /// the only thing keeping a settle or an end behind the row it updates.
    #[test]
    fn the_autopilot_log_is_written_in_the_order_it_was_queued() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        let answered = DecisionOutcome::Answered {
            answer: HUMAN_ANSWER.into(),
        };
        writer.send(Arc::new(session));
        for write in [
            AutopilotWrite::Engaged(engagement(false)),
            AutopilotWrite::Decision(Box::new(decision(0))),
            AutopilotWrite::Settle {
                seq: 0,
                outcome: answered.clone(),
            },
            AutopilotWrite::Ended(engagement(true)),
        ] {
            writer.record_autopilot(id, write);
        }
        writer.shutdown(DRAIN_TIMEOUT);

        let database = SessionDatabase::open(&dir).unwrap();
        let [decision] = database
            .load_autopilot_decisions(id)
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(decision.outcome, Some(answered), "{SETTLED_BEHIND_INSERT}");
        assert_eq!(
            database.load_autopilot_engagements(id).unwrap(),
            [engagement(true)],
            "{ENGAGEMENT_LOGGED}"
        );
    }

    fn goal_record(ended: bool) -> StoredGoalRecord {
        StoredGoalRecord {
            goal: GOAL,
            condition: GOAL_CONDITION.into(),
            set_at_ms: ENGAGED_AT_MS,
            set_history_len: ENGAGED_HISTORY_LEN,
            ended_at_ms: ended.then_some(ENDED_AT_MS),
            ended_history_len: ended.then_some(ENDED_HISTORY_LEN),
            end: ended.then_some(GoalEnd::Met),
            evaluations: u32::from(ended),
            elapsed_ms: 0,
            usage: StoredTokenUsage::default(),
            cost_usd: 0.0,
            subscription_cost_usd: 0.0,
        }
    }

    fn goal_evaluation(seq: u64) -> StoredGoalEvaluation {
        StoredGoalEvaluation {
            seq,
            goal: GOAL,
            evaluation: 1,
            started_at_ms: ENGAGED_AT_MS,
            at_ms: ENDED_AT_MS,
            history_len: ENDED_HISTORY_LEN,
            verdict: Some(GOAL_VERDICT.into()),
            reason: DECISION_REASON.into(),
            outcome: GoalEvaluationOutcome::Applied,
            model: None,
            usage: None,
            cost: None,
        }
    }

    /// The goal's end is an update, so it lands only behind the start queued
    /// ahead of it.
    #[test]
    fn the_goal_log_is_written_in_the_order_it_was_queued() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        writer.send(Arc::new(session));
        for write in [
            GoalLogWrite::Begun(goal_record(false)),
            GoalLogWrite::Evaluated(Box::new(goal_evaluation(1))),
            GoalLogWrite::Ended(goal_record(true)),
        ] {
            writer.record_goal_log(id, write);
        }
        writer.shutdown(DRAIN_TIMEOUT);

        let database = SessionDatabase::open(&dir).unwrap();
        assert_eq!(
            database.load_goals(id).unwrap(),
            [goal_record(true)],
            "{GOAL_ENDED_BEHIND_START}"
        );
        assert_eq!(
            database.load_goal_evaluations(id).unwrap(),
            [goal_evaluation(1)]
        );
    }

    fn engine_decision(seq: u64, anchor: StoredDecisionAnchor) -> StoredEngineDecision {
        StoredEngineDecision {
            seq,
            at_ms: seq,
            feature: ENGINE_FEATURE.into(),
            mode: ENGINE_MODE.into(),
            outcome: StoredDecisionOutcome::Acted,
            summary: ENGINE_SUMMARY.into(),
            details: Vec::new(),
            agent: None,
            anchor,
            screening: None,
        }
    }

    #[test_case(true; "after_the_session_save_queued_ahead_of_them")]
    #[test_case(false; "dropped_without_a_session_row")]
    fn engine_decisions_are_logged_in_order(saved: bool) {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        if saved {
            writer.send(Arc::new(session));
        }
        let logged = [
            engine_decision(1, StoredDecisionAnchor::History(0)),
            engine_decision(2, StoredDecisionAnchor::Tool(ENGINE_TOOL_ID.into())),
        ];
        for decision in &logged {
            writer.record_engine_decision(id, decision.clone());
        }
        writer.shutdown(DRAIN_TIMEOUT);

        let stored = SessionDatabase::open(&dir)
            .unwrap()
            .load_engine_decisions(id)
            .unwrap();
        let expected: &[StoredEngineDecision] = if saved { &logged } else { &[] };
        assert_eq!(stored, expected);
    }

    #[test]
    fn delete_discards_pending_snapshot() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let session = StoredSession::new("test-model", "/tmp/c");
        let id = session.id;
        writer.send(Arc::new(session));
        let (done_tx, done_rx) = flume::bounded(1);
        writer.delete(id, move |res| {
            let _ = done_tx.send(res);
        });
        writer.shutdown(DRAIN_TIMEOUT);

        assert!(done_rx.recv().unwrap().is_ok());
        assert!(StoredSession::load(id, &dir).is_err());
    }

    #[test]
    fn workspace_tabs_keep_only_sessions_present_after_ordered_writes() {
        let (tmp, dir) = state_dir();
        let workspace = tmp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let cwd = workspace.to_string_lossy();
        let (writer, _warn_rx) = writer(&dir);
        let kept = Arc::new(StoredSession::new(MODEL, &cwd));
        let deleted = Arc::new(StoredSession::new(MODEL, &cwd));
        let unsaved = StoredSession::new(MODEL, &cwd);
        let (kept_id, deleted_id, unsaved_id) = (kept.id, deleted.id, unsaved.id);

        writer.save_sync(Arc::clone(&deleted)).unwrap();
        writer.send(kept);
        let (done_tx, done_rx) = flume::bounded(1);
        writer.delete(deleted_id, move |result| {
            let _ = done_tx.send(result);
        });
        writer.persist_workspace_tabs(
            workspace.clone(),
            WorkspaceTabs {
                open: vec![kept_id, deleted_id, unsaved_id, kept_id],
                focused: Some(deleted_id),
            },
        );
        writer.shutdown(DRAIN_TIMEOUT);

        done_rx.recv().unwrap().unwrap();
        assert_eq!(
            caudra_storage::state::read_workspace_tabs(&dir, &workspace).unwrap(),
            Some(WorkspaceTabs {
                open: vec![kept_id],
                focused: None,
            })
        );
    }

    #[test_case(false; "missing_workspace")]
    #[test_case(true; "renamed_workspace")]
    fn checked_shutdown_saves_missing_workspace_tabs_with_exact_path_matching(renamed: bool) {
        let (tmp, dir) = state_dir();
        let cwd = tmp.path().join(WORKSPACE);
        let destination = tmp.path().join(OTHER_WORKSPACE);
        if renamed {
            fs::create_dir(&cwd).unwrap();
        }
        let (writer, warn_rx) = writer(&dir);
        let kept = Arc::new(StoredSession::new(MODEL, &cwd.to_string_lossy()));
        let kept_id = kept.id;
        writer.save_sync(kept).unwrap();
        let mut open = vec![kept_id];
        for path in [cwd.join(OTHER_WORKSPACE), destination.clone()] {
            let session = Arc::new(StoredSession::new(MODEL, &path.to_string_lossy()));
            open.push(session.id);
            writer.save_sync(session).unwrap();
        }
        open.extend([kept_id, SessionId::generate()]);
        if renamed {
            fs::rename(&cwd, &destination).unwrap();
        }
        writer.persist_workspace_tabs(
            cwd.clone(),
            WorkspaceTabs {
                open,
                focused: Some(kept_id),
            },
        );

        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();

        assert_eq!(
            caudra_storage::state::read_workspace_tabs(&dir, &cwd).unwrap(),
            Some(WorkspaceTabs {
                open: vec![kept_id],
                focused: Some(kept_id),
            })
        );
        assert_eq!(
            caudra_storage::state::read_workspace_tabs(&dir, &destination).unwrap(),
            None
        );
        assert!(warn_rx.is_empty());
    }

    #[test_case(false; "existing_workspace")]
    #[test_case(true; "missing_workspace")]
    fn checked_shutdown_reports_stored_workspace_path_errors(missing: bool) {
        let (tmp, dir) = state_dir();
        let cwd = tmp.path().join(WORKSPACE);
        if !missing {
            fs::create_dir(&cwd).unwrap();
        }
        let parent = tmp.path().join(BLOCKED_PARENT);
        fs::write(&parent, []).unwrap();
        let stored_cwd = parent.join(OTHER_WORKSPACE);
        let (writer, warn_rx) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, &stored_cwd.to_string_lossy()));
        writer.save_sync(session).unwrap();
        writer.persist_workspace_tabs(cwd.clone(), WorkspaceTabs::default());

        let error = writer.shutdown_checked(DRAIN_TIMEOUT).unwrap_err();

        assert!(matches!(
            error,
            SessionError::Storage(StorageError::Io(error)) if error.kind() == io::ErrorKind::NotADirectory
        ));
        assert!(
            warn_rx
                .recv_timeout(DRAIN_TIMEOUT)
                .unwrap()
                .starts_with(WORKSPACE_TABS_SAVE_FAILED_PREFIX)
        );
        assert_eq!(
            caudra_storage::state::read_workspace_tabs(&dir, &cwd).unwrap(),
            None
        );
    }

    fn spend(model: &str, cost: Option<f64>) -> TurnUsage {
        TurnUsage {
            provider: PROVIDER.into(),
            provider_account: String::new(),
            model: model.into(),
            cwd: CWD.into(),
            purpose: LedgerPurpose::Chat,
            input: 1,
            output: 2,
            cache_creation: 0,
            cache_read: 0,
            cost,
            subscription: false,
        }
    }

    fn queued_spend(cost: Option<f64>, enqueued_at: u64) -> QueuedUsage {
        QueuedUsage {
            turn: spend(MODEL, cost),
            enqueued_at,
        }
    }

    #[test_case(false; "normal_drain")]
    #[test_case(true; "final_drain")]
    fn unavailable_usage_ledger_retains_every_turn_until_recovery(final_drain: bool) {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let turns = vec![queued_spend(Some(1.0), 0), queued_spend(Some(2.0), 0)];
        let usage: PendingUsage = Arc::new(Mutex::new(turns.clone()));

        writer.drain(&Arc::default(), &Arc::default(), &usage);
        assert_eq!(*usage.lock().unwrap(), turns);
        assert!(writer.ledger.is_none());
        let error = writer
            .finish(&Arc::default(), &Arc::default(), &usage)
            .unwrap_err();
        assert_writer_error(error, io::ErrorKind::Other, USAGE_DRAIN_FAILED);
        assert_eq!(*usage.lock().unwrap(), turns);

        fs::remove_dir(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        usage.lock().unwrap().push(queued_spend(None, 0));
        if !final_drain {
            writer.drain(&Arc::default(), &Arc::default(), &usage);
            assert!(usage.lock().unwrap().is_empty());
        }
        writer
            .finish(&Arc::default(), &Arc::default(), &usage)
            .unwrap();
        assert!(usage.lock().unwrap().is_empty());
        let total = UsageLedger::open(&dir).unwrap().lifetime().unwrap();
        assert_eq!(total.cost, 3.0);
        assert_eq!(total.input, 3);
        assert_eq!(total.output, 6);
        assert_eq!(total.priced_turns, 2);
        assert_eq!(total.unpriced_turns, 1);
    }

    #[test_case(0; "first_write_fails")]
    #[test_case(1; "middle_write_fails")]
    #[test_case(2; "last_write_fails")]
    fn usage_retry_does_not_replay_committed_turns(failed_index: usize) {
        let (_tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let mut turns = vec![queued_spend(Some(1.0), 0), queued_spend(Some(2.0), 0)];
        turns.insert(failed_index, queued_spend(Some(f64::NAN), 0));
        let usage: PendingUsage = Arc::new(Mutex::new(turns));

        writer.flush_usage(&usage);

        assert_eq!(usage.lock().unwrap().len(), 1);
        assert!(usage.lock().unwrap()[0].turn.cost.unwrap().is_nan());
        let error = writer
            .finish(&Arc::default(), &Arc::default(), &usage)
            .unwrap_err();
        assert_writer_error(error, io::ErrorKind::Other, USAGE_DRAIN_FAILED);
        let total = UsageLedger::open(&dir).unwrap().lifetime().unwrap();
        assert_eq!(total.cost, 3.0);
        assert_eq!(total.priced_turns, 2);
        assert_eq!(total.input, 2);

        usage.lock().unwrap()[0].turn.cost = Some(3.0);
        writer.flush_usage(&usage);
        writer
            .finish(&Arc::default(), &Arc::default(), &usage)
            .unwrap();

        assert!(usage.lock().unwrap().is_empty());
        let total = UsageLedger::open(&dir).unwrap().lifetime().unwrap();
        assert_eq!(total.cost, 6.0);
        assert_eq!(total.priced_turns, 3);
        assert_eq!(total.input, 3);
        assert_eq!(total.output, 6);
    }

    #[test_case(Some(2.0), 3.0; "spend_commits_with_the_save")]
    #[test_case(Some(f64::NAN), 0.0; "refused_spend_leaves_the_save_alone")]
    fn spend_commits_with_the_session_save_of_its_pass(
        second_cost: Option<f64>,
        carried_cost: f64,
    ) {
        let (_tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let pending: Pending = Arc::default();
        lock(&pending).insert(session.id, Entry::save(Arc::clone(&session), None));
        let turns = vec![queued_spend(Some(1.0), 0), queued_spend(second_cost, 0)];
        let usage: PendingUsage = Arc::new(Mutex::new(turns.clone()));

        writer.flush(&pending, &usage);

        assert!(writer.cursors.contains_key(&session.id));
        assert!(writer.ledger.is_none());
        let total = UsageLedger::open(&dir).unwrap().lifetime().unwrap();
        assert_eq!(total.cost, carried_cost);
        let left = usage.lock().unwrap().len();
        assert_eq!(left, if carried_cost == 0.0 { turns.len() } else { 0 });

        if left > 0 {
            usage.lock().unwrap()[1].turn.cost = Some(2.0);
            writer.flush_usage(&usage);
            assert!(usage.lock().unwrap().is_empty());
            let total = UsageLedger::open(&dir).unwrap().lifetime().unwrap();
            assert_eq!(total.cost, 3.0);
            assert_eq!(total.priced_turns, 2);
        }
    }

    #[test]
    fn a_pass_that_picks_up_a_long_queued_save_says_what_it_did() {
        let (_tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let queued = Instant::now().checked_sub(SLOW_PASS_THRESHOLD).unwrap();
        let pending: Pending = Arc::default();
        lock(&pending).insert(
            session.id,
            Entry::Save(QueuedSave {
                session: Arc::clone(&session),
                waiters: Vec::new(),
                queued,
            }),
        );
        let passes = SlowPasses::default();

        passes.during(|| writer.drain(&pending, &Arc::default(), &Arc::default()));

        let recorded = passes.recorded();
        assert_eq!(recorded.len(), 1, "{SLOW_PASS_UNREPORTED}");
        let fields = &recorded[0];
        assert!(fields[QUEUE_MS_FIELD] >= SLOW_PASS_THRESHOLD.as_millis());
        assert_eq!(fields[SESSIONS_FIELD], 1);
        assert_eq!(fields[BATCH_FIELD], 1);
        assert!(fields.contains_key(PASS_MS_FIELD));
        assert!(fields.contains_key(FSYNC_MS_FIELD));
    }

    /// The numeric fields of every slow-pass warning logged on this thread
    /// while it records.
    #[derive(Clone, Default)]
    struct SlowPasses(Arc<Mutex<Vec<HashMap<&'static str, u128>>>>);

    impl SlowPasses {
        fn during<T>(&self, run: impl FnOnce() -> T) -> T {
            tracing::subscriber::with_default(self.clone(), run)
        }

        fn recorded(&self) -> Vec<HashMap<&'static str, u128>> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Subscriber for SlowPasses {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(UNUSED_SPAN)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &Event<'_>) {
            let mut fields = EventFields::default();
            event.record(&mut fields);
            if fields.message == SLOW_PASS {
                self.0.lock().unwrap().push(fields.numbers);
            }
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    #[derive(Default)]
    struct EventFields {
        message: String,
        numbers: HashMap<&'static str, u128>,
    }

    impl Visit for EventFields {
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.numbers.insert(field.name(), value.into());
        }

        fn record_u128(&mut self, field: &Field, value: u128) {
            self.numbers.insert(field.name(), value);
        }

        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            if field.name() == MESSAGE_FIELD {
                self.message = format!("{value:?}");
            }
        }
    }

    #[test]
    fn spend_waits_for_its_own_write_when_the_save_fails() {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let pending: Pending = Arc::default();
        lock(&pending).insert(session.id, Entry::save(Arc::clone(&session), None));
        let turns = vec![queued_spend(Some(1.0), 0), queued_spend(Some(2.0), 0)];
        let usage: PendingUsage = Arc::new(Mutex::new(turns.clone()));

        writer.flush(&pending, &usage);

        assert!(!writer.cursors.contains_key(&session.id));
        assert_eq!(*usage.lock().unwrap(), turns);
        fs::remove_dir(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        writer.flush_usage(&usage);
        assert!(usage.lock().unwrap().is_empty());
        let total = UsageLedger::open(&dir).unwrap().lifetime().unwrap();
        assert_eq!(total.cost, 3.0);
        assert_eq!(total.priced_turns, 2);
    }

    #[test_case(false; "ledger_open_failure")]
    #[test_case(true; "ledger_write_failure")]
    fn usage_retry_preserves_enqueue_hour_and_month(write_failure: bool) {
        let month_start = MONTH_START
            .parse::<DateTime>()
            .unwrap()
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp()
            .as_second() as u64;
        let boundary = bucket_for(month_start + BUCKET_SECONDS - 1) as u64;
        let enqueued_at = boundary - 1;
        let (_tmp, dir) = state_dir();
        if !write_failure {
            block_session_database(&dir);
        }
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let usage: PendingUsage = Arc::new(Mutex::new(vec![queued_spend(
            Some(if write_failure { f64::NAN } else { 1.0 }),
            enqueued_at,
        )]));

        writer.flush_usage(&usage);
        assert_eq!(usage.lock().unwrap().len(), 1);
        assert_eq!(usage.lock().unwrap()[0].enqueued_at, enqueued_at);
        let error = writer
            .finish(&Arc::default(), &Arc::default(), &usage)
            .unwrap_err();
        assert_writer_error(error, io::ErrorKind::Other, USAGE_DRAIN_FAILED);
        assert_eq!(usage.lock().unwrap()[0].enqueued_at, enqueued_at);

        if write_failure {
            usage.lock().unwrap()[0].turn.cost = Some(1.0);
        } else {
            fs::remove_dir(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        }
        usage
            .lock()
            .unwrap()
            .push(queued_spend(Some(2.0), boundary));
        writer.flush_usage(&usage);
        writer
            .finish(&Arc::default(), &Arc::default(), &usage)
            .unwrap();

        assert!(usage.lock().unwrap().is_empty());
        let ledger = UsageLedger::open(&dir).unwrap();
        let buckets = ledger.buckets(None).unwrap();
        assert_eq!(buckets.len(), 2);
        for (timestamp, cost) in [(enqueued_at, 1.0), (boundary, 2.0)] {
            let bucket = buckets
                .iter()
                .find(|bucket| bucket.bucket_start == bucket_for(timestamp))
                .unwrap();
            assert_eq!(bucket.cost, cost);
            assert_eq!(bucket.priced_turns, 1);
        }
        let total = ledger.lifetime().unwrap();
        assert_eq!(total.by_month.len(), 2);
        for (month, cost) in [(PREVIOUS_MONTH, 1.0), (NEXT_MONTH, 2.0)] {
            let slice = total
                .by_month
                .iter()
                .find(|slice| slice.label == month)
                .unwrap();
            assert_eq!(slice.cost, cost);
            assert_eq!(slice.turns, 1);
        }
    }

    #[test_case(false; "ledger_open_failure")]
    #[test_case(true; "ledger_write_failure")]
    fn checked_shutdown_reports_unsaved_usage(write_failure: bool) {
        let (_tmp, dir) = state_dir();
        if !write_failure {
            block_session_database(&dir);
        }
        let (writer, _warn_rx) = writer(&dir);
        let usage = Arc::clone(&writer.usage);
        writer.record_usage(spend(
            MODEL,
            Some(if write_failure { f64::NAN } else { 1.0 }),
        ));
        if write_failure {
            writer
                .save_sync(Arc::new(StoredSession::new(MODEL, CWD)))
                .unwrap();
        }

        let error = writer.shutdown_checked(DRAIN_TIMEOUT).unwrap_err();

        assert_writer_error(error, io::ErrorKind::Other, USAGE_DRAIN_FAILED);
        assert_eq!(usage.lock().unwrap().len(), 1);
        assert_eq!(Arc::strong_count(&usage), 1);
    }

    #[test]
    fn queued_usage_is_drained_before_relocation_and_merged_once() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        writer.save_sync(Arc::clone(&session)).unwrap();
        let release = pause_writer(&writer);
        writer.record_usage(spend(MODEL, Some(1.0)));
        writer.record_usage(spend(MODEL, Some(2.0)));
        let mut destination_turn = spend(MODEL, Some(3.0));
        destination_turn.cwd = RELOCATION_DESTINATION.into();
        writer.record_usage(destination_turn);
        assert_eq!(writer.usage.lock().unwrap().len(), 3);
        release.send(()).unwrap();
        writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();

        let ledger = UsageLedger::open(&dir).unwrap();
        let before = ledger.lifetime().unwrap();
        assert_eq!(before.cost, 6.0);
        assert_eq!(before.priced_turns, 3);
        let mut database = SessionDatabase::open(&dir).unwrap();
        let result = database
            .relocate_sessions(&SessionRelocation {
                sessions: database.local_session_locations().unwrap(),
                source_cwd: Some(CWD.into()),
                destination: RELOCATION_DESTINATION.into(),
                include_project_usage: true,
                keep_plan: false,
            })
            .unwrap();

        assert_eq!(result.sessions_moved, 1);
        assert!(result.project_usage.unwrap().buckets_moved > 0);
        assert_eq!(
            StoredSession::load(session.id, &dir).unwrap().cwd,
            RELOCATION_DESTINATION
        );
        assert!(
            ledger
                .buckets(None)
                .unwrap()
                .iter()
                .all(|bucket| bucket.cwd == RELOCATION_DESTINATION)
        );
        let after = ledger.lifetime().unwrap();
        assert_eq!(after.cost, before.cost);
        assert_eq!(after.input, before.input);
        assert_eq!(after.output, before.output);
        assert_eq!(after.priced_turns, before.priced_turns);
        let repeated = database
            .relocate_project_usage(CWD, RELOCATION_DESTINATION)
            .unwrap();
        assert_eq!(repeated.buckets_moved, 0);
        assert_eq!(ledger.lifetime().unwrap(), after);
    }

    #[test]
    fn every_recorded_turn_reaches_the_ledger() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);

        writer.record_usage(spend(MODEL, Some(1.0)));
        writer.record_usage(spend(MODEL, Some(2.0)));
        writer.record_usage(spend(MODEL, None));
        writer.shutdown(DRAIN_TIMEOUT);

        let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cost, 3.0, "{TURNS_ACCUMULATE}");
        assert_eq!(rows[0].priced_turns, 2, "{TURNS_ACCUMULATE}");
        assert_eq!(rows[0].unpriced_turns, 1, "{TURNS_ACCUMULATE}");
        assert_eq!(rows[0].input, 3, "{TURNS_ACCUMULATE}");
    }

    #[test]
    fn deleting_a_session_leaves_its_recorded_spend_behind() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let mut session = StoredSession::new(MODEL, CWD);
        push_history_message(&mut session, user_message(0));
        let id = session.id;
        writer.save_sync(Arc::new(session)).unwrap();
        writer.record_usage(spend(MODEL, Some(9.0)));
        writer.record_usage(spend(MODEL, Some(1.0)));

        writer.delete_sync(id).unwrap();
        writer.shutdown(DRAIN_TIMEOUT);

        assert!(StoredSession::load(id, &dir).is_err());
        let rows = UsageLedger::open(&dir).unwrap().buckets(None).unwrap();
        assert_eq!(rows.len(), 1, "{SPEND_OUTLIVES}");
        assert_eq!(rows[0].cost, 10.0, "{SPEND_OUTLIVES}");
    }

    #[test_case(false; "legacy_save")]
    #[test_case(true; "timed_save")]
    fn synchronous_save_is_visible_before_it_returns(timed: bool) {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let mut session = StoredSession::new(MODEL, CWD);
        push_history_message(&mut session, user_message(0));
        let id = session.id;

        if timed {
            writer.save_sync_timeout(Arc::new(session), DRAIN_TIMEOUT)
        } else {
            writer.save_sync(Arc::new(session))
        }
        .unwrap();

        assert!(StoredSession::load(id, &dir).is_ok());
        writer.shutdown(DRAIN_TIMEOUT);
    }

    #[test]
    fn newer_save_resolves_superseded_delete_callback_once() {
        let pending: Pending = Arc::default();
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let id = session.id;
        let (done_tx, done_rx) = flume::unbounded();
        let callback = move |result| {
            let _ = done_tx.send(result);
        };

        lock(&pending).insert(id, Entry::Delete(Box::new(callback)));
        if let Some(superseded) = supersede(&mut lock(&pending), id, Entry::save(session, None)) {
            resolve_entry(superseded, Err(superseded_error(id)));
        }

        let error = done_rx.recv().unwrap().unwrap_err().to_string();
        assert!(error.contains("superseded"), "{error}");
        assert!(done_rx.try_recv().is_err());
        assert!(matches!(lock(&pending).get(&id), Some(Entry::Save(_))));
    }

    #[test]
    fn save_sync_and_delete_interleaving_resolves_each_superseded_callback() {
        let pending: Pending = Arc::default();
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let id = session.id;
        let (save_tx, save_rx) = flume::bounded(1);
        let (delete_tx, delete_rx) = flume::bounded(1);

        lock(&pending).insert(id, Entry::save(Arc::clone(&session), Some(save_tx)));
        let delete = Entry::Delete(Box::new(move |result| {
            let _ = delete_tx.send(result);
        }));
        if let Some(superseded) = supersede(&mut lock(&pending), id, delete) {
            resolve_entry(superseded, Err(superseded_error(id)));
        }
        if let Some(superseded) = supersede(&mut lock(&pending), id, Entry::save(session, None)) {
            resolve_entry(superseded, Err(superseded_error(id)));
        }

        assert!(
            save_rx
                .recv()
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("superseded")
        );
        assert!(
            delete_rx
                .recv()
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("superseded")
        );
        assert!(save_rx.try_recv().is_err());
        assert!(delete_rx.try_recv().is_err());
        assert!(matches!(lock(&pending).get(&id), Some(Entry::Save(_))));
    }

    /// A fresh writer has no in-memory cursor for this live snapshot. Its first
    /// save must use persisted version state and replace a diverged collection,
    /// never infer a suffix from an unrelated cursor.
    #[test]
    fn reopened_log_rewrites_diverged_file_instead_of_appending() {
        let (_tmp, dir) = state_dir();
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        for i in 0..5 {
            push_history_message(&mut session, user_message(i));
        }
        let (first, _first_warn_rx) = writer(&dir);
        first.send(Arc::new(session.clone()));
        first.shutdown(DRAIN_TIMEOUT);

        session.truncate_messages(2);
        push_history_message(
            &mut session,
            caudra_providers::Message::user(RESUMED_MSG.into()),
        );
        session.insert_tool_output(
            TOOL_ID.into(),
            crate::ToolOutput::Plain(TOOL_TEXT.to_string().into()),
        );
        session.set_title(TITLE.into());

        let (second, second_warn_rx) = writer(&dir);
        second.send(Arc::new(session.clone()));
        second.shutdown(DRAIN_TIMEOUT);

        let loaded = StoredSession::load(id, &dir).unwrap();
        assert_eq!(
            message_texts(&loaded),
            [msg_text(0), msg_text(1), RESUMED_MSG.to_string()]
        );
        assert_eq!(loaded.title, TITLE);
        match loaded.tool_outputs().get(TOOL_ID).map(Arc::as_ref) {
            Some(crate::ToolOutput::Plain(out)) => assert_eq!(out.text, TOOL_TEXT),
            other => panic!("tool output lost: {other:?}"),
        }
        assert!(second_warn_rx.is_empty());
    }

    /// A disk that keeps failing warns once, not once per frame, and says so
    /// exactly once when writes start working again.
    #[test]
    fn failing_flush_warns_once_and_reports_recovery() {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (writer, warn_rx) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let id = session.id;

        writer.send(Arc::clone(&session));
        let warning = warn_rx.recv_timeout(DRAIN_TIMEOUT).unwrap();
        assert!(warning.starts_with(SAVE_FAILED_PREFIX), "{warning}");

        // The save is enqueued before the delete, so the flush that runs the
        // delete has already drained it; a repeat failure must stay silent.
        writer.send(Arc::clone(&session));
        let (done_tx, done_rx) = flume::bounded(1);
        writer.delete(SessionId::generate(), move |res| {
            let _ = done_tx.send(res);
        });
        assert!(done_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().is_err());
        assert!(warn_rx.is_empty(), "second failure warned again");

        std::fs::remove_dir(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        writer.send(session);
        let recovered = warn_rx.recv_timeout(DRAIN_TIMEOUT).unwrap();
        assert_eq!(recovered, SAVE_RECOVERED);
        writer.shutdown(DRAIN_TIMEOUT);

        assert!(warn_rx.is_empty());
        assert!(StoredSession::load(id, &dir).is_ok());
    }

    /// A save enqueued after a delete must win: clear a draft and retype it
    /// fast enough, and the queued delete used to unlink the file the retype
    /// had just saved.
    #[test]
    fn save_enqueued_after_delete_survives() {
        let (_tmp, dir) = state_dir();
        let (writer, warn_rx) = writer(&dir);
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        push_history_message(&mut session, user_message(0));
        writer.send(Arc::new(session.clone()));
        writer.delete(id, |_| {});
        push_history_message(
            &mut session,
            caudra_providers::Message::user(RESUMED_MSG.into()),
        );
        writer.send(Arc::new(session));
        writer.shutdown(DRAIN_TIMEOUT);

        let loaded = StoredSession::load(id, &dir).unwrap_or_else(|error| {
            panic!(
                "recreated session missing: {error}; warnings: {:?}",
                warn_rx.try_iter().collect::<Vec<_>>()
            )
        });
        assert_eq!(
            message_texts(&loaded),
            [msg_text(0), RESUMED_MSG.to_string()]
        );
        assert!(warn_rx.is_empty());
    }

    /// A failed write stays queued: `checkpoint` never resends an unchanged
    /// revision, so the writer owns the retry, and the shutdown flush is the
    /// last one.
    #[test_case(false; "legacy_shutdown")]
    #[test_case(true; "checked_shutdown")]
    fn failed_write_is_retried_by_a_later_flush(checked: bool) {
        let (_tmp, dir) = state_dir();
        block_session_database(&dir);
        let (writer, warn_rx) = writer(&dir);
        let session = Arc::new(StoredSession::new(MODEL, CWD));
        let id = session.id;

        writer.send(session);
        let warning = warn_rx.recv_timeout(DRAIN_TIMEOUT).unwrap();
        assert!(warning.starts_with(SAVE_FAILED_PREFIX), "{warning}");

        std::fs::remove_dir(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        if checked {
            writer.shutdown_checked(DRAIN_TIMEOUT).unwrap();
        } else {
            writer.shutdown(DRAIN_TIMEOUT);
        }

        assert!(StoredSession::load(id, &dir).is_ok());
        assert_eq!(warn_rx.recv_timeout(DRAIN_TIMEOUT).unwrap(), SAVE_RECOVERED);
    }

    #[test]
    fn failed_write_keeps_its_cursor_for_retry() {
        let (_tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let mut stale = StoredSession::new(MODEL, CWD);
        let id = stale.id;
        writer.write(&stale).unwrap();
        let mut external = StoredSession::load(id, &dir).unwrap();
        external.set_title("external".into());
        external.save(&dir).unwrap();
        stale.set_title("stale".into());

        let error = writer.write(&stale).unwrap_err();

        assert!(matches!(
            error,
            SessionError::ConcurrentSessionWriter { .. }
        ));
        assert_eq!(writer.cursors[&id].write_version(), 0);
    }

    #[test]
    fn queued_resumed_snapshot_adopts_the_writers_own_commit() {
        let (_tmp, dir) = state_dir();
        let mut stored = StoredSession::new(MODEL, CWD);
        stored.save(&dir).unwrap();
        let first = stored.clone();
        let mut queued = stored.clone();
        queued.set_title("queued".into());
        let (warn_tx, warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);

        writer.write(&first).unwrap();
        writer.write(&queued).unwrap();

        assert_eq!(
            StoredSession::load(stored.id, &dir).unwrap().title,
            "queued"
        );
        assert!(warn_rx.is_empty());
    }

    #[test]
    fn queued_snapshot_never_adopts_an_unrelated_lineage() {
        let (_tmp, dir) = state_dir();
        let mut stored = StoredSession::new(MODEL, CWD);
        stored.save(&dir).unwrap();
        let first = StoredSession::load(stored.id, &dir).unwrap();
        let mut unrelated = StoredSession::load(stored.id, &dir).unwrap();
        unrelated.set_title("unrelated stale".into());
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        writer.write(&first).unwrap();

        assert!(matches!(
            writer.write(&unrelated),
            Err(SessionError::ConcurrentSessionWriter { .. })
        ));
        assert_ne!(
            StoredSession::load(stored.id, &dir).unwrap().title,
            unrelated.title
        );
    }

    /// Writes a session, then advances its stored version from outside this
    /// writer, as another Caudra does once this one has released the session.
    fn released_and_advanced_elsewhere(writer: &mut Writer, dir: &StateDir) -> SessionId {
        let released = StoredSession::new(MODEL, CWD);
        writer.write(&released).unwrap();
        let mut elsewhere = StoredSession::load(released.id, dir).unwrap();
        elsewhere.set_title(ELSEWHERE_TITLE.into());
        elsewhere.save(dir).unwrap();
        released.id
    }

    /// Releasing a session keeps this writer's cursor for it. Reopening the
    /// session after another Caudra saved it must save on top of that, not
    /// fail every write against the cursor left from before.
    #[test_case(true; "seeded_by_resume")]
    #[test_case(false; "loaded_without_cursor")]
    fn reopened_session_saves_after_another_process_advanced_it(seeded: bool) {
        let (_tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let id = released_and_advanced_elsewhere(&mut writer, &dir);
        let (mut reopened, cursor) = crate::open_stored_session_with_cursor(id, &dir).unwrap();
        let loaded_version = cursor.write_version();
        if seeded {
            writer.seeded_cursors.lock().unwrap().insert(id, cursor);
        }
        reopened.set_title(REOPENED_TITLE.into());

        writer.write(&reopened).unwrap();

        assert_eq!(StoredSession::load(id, &dir).unwrap().title, REOPENED_TITLE);
        assert_eq!(writer.cursors[&id].write_version(), loaded_version + 1);
        assert!(writer.cursors[&id].shares_lineage(&reopened));
        assert!(writer.seeded_cursors.lock().unwrap().is_empty());
    }

    #[test]
    fn deleting_a_released_session_another_process_advanced_succeeds() {
        let (_tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let id = released_and_advanced_elsewhere(&mut writer, &dir);

        let (result, recreation) = writer.delete(id);

        result.unwrap();
        assert!(recreation.is_some());
        assert!(StoredSession::load(id, &dir).is_err());
    }

    /// `journal_size_limit` leaves the file at the retention limit, so a latch
    /// that cleared below it would arm once and never again.
    #[test]
    fn the_wal_warning_clears_where_the_retention_limit_leaves_the_file() {
        let (_tmp, dir) = state_dir();
        let (warn_tx, _warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);

        assert!(
            !writer.wal_outgrew_its_limit(WAL_RETENTION_LIMIT_BYTES),
            "{WAL_AT_LIMIT_WARNED}"
        );
        assert!(
            writer.wal_outgrew_its_limit(WAL_WARNING_BYTES),
            "{WAL_GROWTH_SILENT}"
        );
        assert!(
            !writer.wal_outgrew_its_limit(WAL_WARNING_BYTES),
            "{WAL_WARNED_TWICE}"
        );
        assert!(
            !writer.wal_outgrew_its_limit(WAL_RETENTION_LIMIT_BYTES),
            "{WAL_AT_LIMIT_WARNED}"
        );
        assert!(
            writer.wal_outgrew_its_limit(WAL_WARNING_BYTES),
            "{WAL_LATCH_STUCK}"
        );
    }

    /// A session past the ceiling stops opening in the terminal UI, so the
    /// warning has to arrive while there is still room to trim or fork, and has
    /// to say which session to act on without repeating itself on every save.
    #[test]
    fn the_session_size_warning_arrives_once_before_the_ceiling() {
        let (_tmp, dir) = state_dir();
        let (warn_tx, warn_rx) = flume::unbounded();
        let mut writer = bare_writer(&dir, warn_tx);
        let limit = eager_load_limit();
        let over = limit / 100 * SESSION_LOAD_WARNING_PERCENT;
        let id = SessionId::generate();

        writer.report_session_growth(id, over - 1);
        assert!(warn_rx.try_recv().is_err(), "{SIZE_WARNED_TOO_EARLY}");

        writer.report_session_growth(id, over);
        let warning = warn_rx.try_recv().expect(SIZE_GROWTH_SILENT);
        assert!(
            warning.contains(&format!("caudra storage trim {id}")),
            "{SIZE_REMEDY_MISSING}"
        );

        writer.report_session_growth(id, limit);
        assert!(warn_rx.try_recv().is_err(), "{SIZE_WARNED_TWICE}");

        writer.report_session_growth(id, 0);
        writer.report_session_growth(id, over);
        assert!(warn_rx.try_recv().is_ok(), "{SIZE_LATCH_STUCK}");
    }

    /// A delete invalidates the ordinary cursor and creates a tombstone. Only
    /// this process's writers of the state directory retain the explicit
    /// version needed to recreate the session from a later snapshot.
    #[test]
    fn session_recreated_after_delete_is_written_in_full() {
        let (_tmp, dir) = state_dir();
        let (writer, warn_rx) = writer(&dir);
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        push_history_message(&mut session, user_message(0));
        writer.send(Arc::new(session.clone()));

        let (done_tx, done_rx) = flume::bounded(1);
        writer.delete(id, move |res| {
            let _ = done_tx.send(res);
        });
        done_rx.recv_timeout(DRAIN_TIMEOUT).unwrap().unwrap();
        assert!(StoredSession::load(id, &dir).is_err());

        push_history_message(
            &mut session,
            caudra_providers::Message::user(RESUMED_MSG.into()),
        );
        writer.send(Arc::new(session));
        writer.shutdown(DRAIN_TIMEOUT);

        let loaded = StoredSession::load(id, &dir).unwrap();
        assert_eq!(
            message_texts(&loaded),
            [msg_text(0), RESUMED_MSG.to_string()]
        );
        assert!(warn_rx.is_empty());
    }

    /// A UI restart stops the writer that dropped an emptied tab's record, and
    /// the tab, still open, saves its next prompt through the writer after it.
    #[test]
    fn a_session_deleted_before_a_writer_restart_saves_again() {
        let (_tmp, dir) = state_dir();
        let (deleting, _) = writer(&dir);
        let mut session = StoredSession::new(MODEL, CWD);
        let id = session.id;
        push_history_message(&mut session, user_message(0));
        deleting.save_sync(Arc::new(session.clone())).unwrap();
        deleting.delete_sync(id).unwrap();
        deleting.shutdown_checked(DRAIN_TIMEOUT).unwrap();

        let (next, warn_rx) = writer(&dir);
        push_history_message(
            &mut session,
            caudra_providers::Message::user(RESUMED_MSG.into()),
        );
        next.save_sync(Arc::new(session)).unwrap();
        next.shutdown_checked(DRAIN_TIMEOUT).unwrap();

        let loaded = StoredSession::load(id, &dir).unwrap();
        assert_eq!(
            message_texts(&loaded),
            [msg_text(0), RESUMED_MSG.to_string()]
        );
        assert!(warn_rx.is_empty());
    }

    /// A session deleted for good lets its lease go, and nothing saves it from this process
    /// again, so its recreation must not stay for the process lifetime.
    #[test]
    fn a_released_deleted_session_leaves_no_recreation_behind() {
        let (_tmp, dir) = state_dir();
        let (writer, _warn_rx) = writer(&dir);
        let saved_and_deleted = |lease: &SessionLease| {
            let mut session = StoredSession::new(MODEL, CWD);
            session.id = lease.id();
            push_history_message(&mut session, user_message(0));
            writer.save_sync(Arc::new(session)).unwrap();
            writer.delete_sync(lease.id()).unwrap();
        };
        let open = SessionLease::acquire(&dir, SessionId::generate()).unwrap();
        let closed = SessionLease::acquire(&dir, SessionId::generate()).unwrap();
        let last = SessionLease::acquire(&dir, SessionId::generate()).unwrap();
        saved_and_deleted(&open);
        saved_and_deleted(&closed);
        drop(closed);

        saved_and_deleted(&last);

        let kept: HashSet<SessionId> = recreations(&dir).lock().unwrap().keys().copied().collect();
        assert_eq!(kept, HashSet::from([open.id(), last.id()]));
    }
}
