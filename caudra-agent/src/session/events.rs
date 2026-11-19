use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::id::SessionId;
use flume::{Receiver, RecvError, RecvTimeoutError, Selector, SendError, Sender, TryRecvError};
use tracing::warn;

use crate::types::LEARNING_EVENT_RUN_ID;
use crate::{AgentEvent, Envelope, EventSender, QueueRevision};

use super::session_queue::SessionQueue;
use super::{EnvelopeSender, RunBoundary, SessionSnapshot};

const LOCAL_BACKLOG_ALARM: usize = 8_192;
/// A TUI tab's backlog: flagged at 65,536 events, cut to a resync at 1,048,576 (about 512 MiB).
pub const TAB_BACKLOG: BacklogLimits = BacklogLimits {
    escalation: 65_536,
    ceiling: 1_048_576,
};

/// What a remote subscriber's link may hold encoded and not yet written, as an ACP connection
/// may hold unread, before the hub cuts it to a resync.
pub const NETWORK_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// How many events a native subscription may hold unread before its reader is told it fell
/// behind, and before the hub stops sending to it so the reader reloads instead.
#[derive(Debug, Clone)]
pub struct BacklogLimits {
    pub escalation: usize,
    pub ceiling: usize,
}

/// The limits a native subscription's reader set, shared with the hub, whether the hub cut the
/// subscription for reaching its ceiling, and how far the reader read.
struct Backlog {
    escalation: AtomicUsize,
    ceiling: AtomicUsize,
    resync: AtomicBool,
    /// The sequence of the last event the reader took.
    read: AtomicU64,
}

impl Backlog {
    fn unbounded(read: u64) -> Arc<Self> {
        Arc::new(Self {
            escalation: AtomicUsize::new(usize::MAX),
            ceiling: AtomicUsize::new(usize::MAX),
            resync: AtomicBool::new(false),
            read: AtomicU64::new(read),
        })
    }

    fn bound(&self, limits: &BacklogLimits) {
        self.escalation.store(limits.escalation, Ordering::Relaxed);
        self.ceiling.store(limits.ceiling, Ordering::Relaxed);
    }

    fn limits(&self) -> BacklogLimits {
        BacklogLimits {
            escalation: self.escalation.load(Ordering::Relaxed),
            ceiling: self.ceiling.load(Ordering::Relaxed),
        }
    }
}

/// Sees every envelope the session publishes, before any subscriber does.
pub(crate) type EnvelopeObserver = Arc<dyn Fn(&Envelope) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum SessionEvent {
    Envelope(SequencedEnvelope),
    Boundary(SessionSnapshot),
}

impl SessionEvent {
    pub fn sequence(&self) -> u64 {
        match self {
            Self::Envelope(event) => event.sequence,
            Self::Boundary(snapshot) => snapshot.sequence,
        }
    }

    pub fn epoch(&self) -> u64 {
        match self {
            Self::Envelope(event) => event.epoch,
            Self::Boundary(snapshot) => snapshot.epoch,
        }
    }

    pub fn into_envelope(self) -> Option<SequencedEnvelope> {
        match self {
            Self::Envelope(event) => Some(event),
            Self::Boundary(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SequencedEnvelope {
    pub sequence: u64,
    pub epoch: u64,
    pub envelope: Arc<Envelope>,
}

impl SequencedEnvelope {
    pub fn into_envelope(self) -> Envelope {
        Arc::unwrap_or_clone(self.envelope)
    }
}

#[derive(Debug)]
pub enum RemoteEvent {
    Envelope(RemoteEnvelope),
    Resync { sequence: u64 },
}

/// An encoded event, whose bytes count against its subscriber's budget until the link wrote
/// them: until this and every clone of it is dropped.
#[derive(Debug, Clone)]
pub struct RemoteEnvelope {
    pub sequence: u64,
    pub epoch: u64,
    pub bytes: Arc<[u8]>,
    _unwritten: Arc<Unwritten>,
}

/// Bytes a remote subscriber's link has not written, given back to its budget on drop.
#[derive(Debug)]
struct Unwritten {
    pending: Arc<Mutex<usize>>,
    bytes: usize,
}

impl Drop for Unwritten {
    fn drop(&mut self) {
        *lock(&self.pending) -= self.bytes;
    }
}

/// Writes a nonempty caller-owned wire projection inside the publication boundary.
pub trait EventEncoder: Send + Sync {
    fn encode(&self, event: &SessionEvent, output: &mut dyn Write) -> io::Result<()>;
}

pub struct NativeSubscription {
    pub snapshot: SessionSnapshot,
    receiver: Receiver<SessionEvent>,
    boundaries: bool,
    backlog: Arc<Backlog>,
}

impl NativeSubscription {
    fn took<E>(&self, event: Result<SessionEvent, E>) -> Result<SessionEvent, E> {
        if let Ok(event) = &event {
            self.backlog.read.store(event.sequence(), Ordering::Relaxed);
        }
        event
    }

    pub fn select<'a, T>(
        &'a self,
        selector: Selector<'a, T>,
        mut handler: impl FnMut(Result<SessionEvent, RecvError>) -> T + 'a,
    ) -> Selector<'a, T> {
        selector.recv(&self.receiver, move |event| handler(self.took(event)))
    }

    pub async fn recv_event_async(&self) -> Result<SessionEvent, RecvError> {
        self.took(self.receiver.recv_async().await)
    }

    pub fn try_recv_event(&self) -> Result<SessionEvent, TryRecvError> {
        self.took(self.receiver.try_recv())
    }

    /// The sequence of the last event the reader took, the snapshot's until it takes one.
    pub fn read(&self) -> u64 {
        self.backlog.read.load(Ordering::Relaxed)
    }

    pub async fn recv_sequenced_async(&self) -> Result<SequencedEnvelope, RecvError> {
        loop {
            if let Some(event) = self.recv_event_async().await?.into_envelope() {
                return Ok(event);
            }
        }
    }

    pub fn try_recv_sequenced(&self) -> Result<SequencedEnvelope, TryRecvError> {
        loop {
            if let Some(event) = self.try_recv_event()?.into_envelope() {
                return Ok(event);
            }
        }
    }

    pub async fn recv_async(&self) -> Result<Envelope, RecvError> {
        self.recv_sequenced_async()
            .await
            .map(SequencedEnvelope::into_envelope)
    }

    pub fn try_recv(&self) -> Result<Envelope, TryRecvError> {
        self.try_recv_sequenced()
            .map(SequencedEnvelope::into_envelope)
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Envelope, RecvTimeoutError> {
        let started = Instant::now();
        loop {
            let event = self.took(
                self.receiver
                    .recv_timeout(timeout.saturating_sub(started.elapsed())),
            )?;
            if let Some(event) = event.into_envelope() {
                return Ok(event.into_envelope());
            }
        }
    }

    pub fn len(&self) -> usize {
        self.receiver.len()
    }

    pub fn is_empty(&self) -> bool {
        self.receiver.is_empty()
    }

    pub fn is_disconnected(&self) -> bool {
        self.receiver.is_disconnected()
    }

    /// Holds this subscription to `limits` from the next event on.
    pub fn bound(&self, limits: &BacklogLimits) {
        self.backlog.bound(limits);
    }

    /// Whether the reader fell behind by more than its escalation limit.
    pub fn lagging(&self) -> bool {
        self.len() > self.backlog.escalation.load(Ordering::Relaxed)
    }

    /// Whether the hub cut this subscription at its ceiling. The events it still holds stop
    /// short of the session's, so the reader must resubscribe and reload from the snapshot.
    pub fn resynced(&self) -> bool {
        self.backlog.resync.load(Ordering::Relaxed)
    }

    pub fn closed() -> Self {
        Self {
            snapshot: SessionSnapshot::default(),
            receiver: flume::unbounded().1,
            boundaries: false,
            backlog: Backlog::unbounded(0),
        }
    }
}

/// A link's subscription to a session's encoded events. What the link took and has not written
/// still counts against its budget, so a link that stalls on the network is cut as one that
/// stops reading is.
pub struct RemoteSubscription {
    pub snapshot: SessionSnapshot,
    receiver: Receiver<RemoteEvent>,
}

impl RemoteSubscription {
    pub async fn recv_async(&self) -> Result<RemoteEvent, RecvError> {
        self.receiver.recv_async().await
    }

    pub fn try_recv(&self) -> Result<RemoteEvent, TryRecvError> {
        self.receiver.try_recv()
    }
}

enum Subscriber {
    Native {
        sender: Sender<SessionEvent>,
        boundaries: bool,
        alarm: bool,
        escalated: bool,
        backlog: Arc<Backlog>,
    },
    Remote {
        sender: Sender<RemoteEvent>,
        pending_bytes: Arc<Mutex<usize>>,
        budget: usize,
        encoder: Arc<dyn EventEncoder>,
    },
}

impl Subscriber {
    fn native(sender: Sender<SessionEvent>, boundaries: bool, backlog: Arc<Backlog>) -> Self {
        Self::Native {
            sender,
            boundaries,
            alarm: false,
            escalated: false,
            backlog,
        }
    }
}

enum TrackedQueue {
    Revision(QueueRevision),
    Listed(Box<SessionQueue>),
}

struct State {
    snapshot: SessionSnapshot,
    queue: Option<TrackedQueue>,
    subscribers: Vec<Subscriber>,
    observer: Option<EnvelopeObserver>,
    closed: bool,
}

impl State {
    fn snapshot(&self) -> SessionSnapshot {
        let (queue_revision, queue) = match &self.queue {
            Some(TrackedQueue::Revision(revision)) => (Some(revision.get()), None),
            Some(TrackedQueue::Listed(queue)) => {
                let listing = queue.listing();
                (Some(listing.revision), Some(Box::new(listing)))
            }
            None => (self.snapshot.queue_revision, self.snapshot.queue.clone()),
        };
        SessionSnapshot {
            queue_revision,
            queue,
            ..self.snapshot.clone()
        }
    }

    fn prune(&mut self) {
        self.subscribers.retain(|subscriber| match subscriber {
            Subscriber::Native { sender, .. } => !sender.is_disconnected(),
            Subscriber::Remote { sender, .. } => !sender.is_disconnected(),
        });
    }
}

#[derive(Clone)]
pub struct SessionEvents(Arc<Mutex<State>>);

impl fmt::Debug for SessionEvents {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionEvents")
            .field("snapshot", &self.snapshot())
            .finish_non_exhaustive()
    }
}

impl SessionEvents {
    pub fn new(snapshot: SessionSnapshot) -> Self {
        Self(Arc::new(Mutex::new(State {
            snapshot,
            queue: None,
            subscribers: Vec::new(),
            observer: None,
            closed: false,
        })))
    }

    pub(crate) fn observe_with(&self, observer: EnvelopeObserver) {
        lock(&self.0).observer = Some(observer);
    }

    pub fn channel(snapshot: SessionSnapshot) -> (EnvelopeSender, Self, NativeSubscription) {
        let hub = Self::new(snapshot);
        let subscription = hub.subscribe_envelopes();
        let sender = EnvelopeSender::session(hub.clone());
        (sender, hub, subscription)
    }

    /// Publishes here as `run_id`, for a client that announces what the session does not.
    /// Dropping it never closes the events, which the session's own sender does.
    pub fn sender(&self, run_id: u64) -> EventSender {
        EventSender::new(EnvelopeSender::beside(self.clone()), run_id)
    }

    pub fn subscribe(&self) -> NativeSubscription {
        self.subscribe_native(true)
    }

    pub fn subscribe_envelopes(&self) -> NativeSubscription {
        self.subscribe_native(false)
    }

    /// Subscribes in place of `cut`, which the hub cut at its ceiling, under the same limits.
    pub fn resubscribe(&self, cut: &NativeSubscription) -> NativeSubscription {
        let subscription = self.subscribe_native(cut.boundaries);
        subscription.bound(&cut.backlog.limits());
        subscription
    }

    fn subscribe_native(&self, boundaries: bool) -> NativeSubscription {
        let mut state = lock(&self.0);
        state.prune();
        let (sender, receiver) = flume::unbounded();
        let snapshot = state.snapshot();
        let backlog = Backlog::unbounded(snapshot.sequence);
        if !state.closed {
            state
                .subscribers
                .push(Subscriber::native(sender, boundaries, Arc::clone(&backlog)));
        }
        NativeSubscription {
            snapshot,
            receiver,
            boundaries,
            backlog,
        }
    }

    /// Has `subscription` hear the boundaries the session opens from now on.
    pub fn hear_boundaries(&self, subscription: &mut NativeSubscription) {
        self.listen_for_boundaries(subscription, false);
    }

    /// [`Self::hear_boundaries`], after the one the session opened since `subscription` was
    /// taken, if it opened one.
    pub fn catch_up_on_boundaries(&self, subscription: &mut NativeSubscription) {
        self.listen_for_boundaries(subscription, true);
    }

    fn listen_for_boundaries(&self, subscription: &mut NativeSubscription, catch_up: bool) {
        let mut state = lock(&self.0);
        let taken = &subscription.snapshot;
        let missed = (catch_up
            && (taken.session_id != state.snapshot.session_id
                || taken.first_run_id != state.snapshot.first_run_id
                || taken.history_revision != state.snapshot.history_revision))
            .then(|| SessionEvent::Boundary(state.snapshot()));
        for subscriber in &mut state.subscribers {
            if let Subscriber::Native {
                sender,
                boundaries,
                backlog,
                ..
            } = subscriber
                && Arc::ptr_eq(backlog, &subscription.backlog)
                && !*boundaries
            {
                *boundaries = true;
                if let Some(missed) = &missed {
                    let _ = sender.send(missed.clone());
                }
            }
        }
        subscription.boundaries = true;
    }

    /// Subscribes beside `first`, which nothing reads meanwhile, so both start at the same event:
    /// the new subscription gets every event `first` still holds, then the same events `first`
    /// gets. Readers of a subscription taken before the session started miss nothing either.
    pub fn subscribe_beside(&self, first: &mut NativeSubscription) -> NativeSubscription {
        let mut state = lock(&self.0);
        let held: Vec<SessionEvent> = first.receiver.drain().collect();
        let beside_backlog = Backlog::unbounded(first.read());
        let [kept, beside] = [&first.backlog, &beside_backlog].map(|backlog| {
            let (sender, receiver) = flume::unbounded();
            for event in &held {
                let _ = sender.send(event.clone());
            }
            if !state.closed {
                state.subscribers.push(Subscriber::native(
                    sender,
                    first.boundaries,
                    Arc::clone(backlog),
                ));
            }
            receiver
        });
        first.receiver = kept;
        state.prune();
        NativeSubscription {
            snapshot: first.snapshot.clone(),
            receiver: beside,
            boundaries: first.boundaries,
            backlog: beside_backlog,
        }
    }

    pub fn subscribe_remote(
        &self,
        byte_budget: usize,
        encoder: Arc<dyn EventEncoder>,
    ) -> RemoteSubscription {
        let mut state = lock(&self.0);
        state.prune();
        let (sender, receiver) = flume::unbounded();
        if !state.closed {
            state.subscribers.push(Subscriber::Remote {
                sender,
                pending_bytes: Arc::default(),
                budget: byte_budget,
                encoder,
            });
        }
        RemoteSubscription {
            snapshot: state.snapshot(),
            receiver,
        }
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        lock(&self.0).snapshot()
    }

    /// The boundary the session last took up.
    pub fn first_run_id(&self) -> u64 {
        lock(&self.0).snapshot.first_run_id
    }

    /// Completes an owner admission in publication order. The callback must
    /// not publish events or call another method on this hub.
    pub fn with_sequence<T>(&self, admission: impl FnOnce(u64) -> T) -> T {
        let state = lock(&self.0);
        admission(state.snapshot.sequence)
    }

    pub fn track_queue(&self, revision: QueueRevision) {
        lock(&self.0).queue = Some(TrackedQueue::Revision(revision));
    }

    /// Lists `queue` in every snapshot, read under the publication lock so no event an attach
    /// misses changed it. The queue must never publish to this hub while it holds its own lock.
    pub fn list_queue(&self, queue: SessionQueue) {
        lock(&self.0).queue = Some(TrackedQueue::Listed(Box::new(queue)));
    }

    pub fn reset(&self, session_id: Option<SessionId>, first_run_id: u64, history_revision: u64) {
        self.reset_with(session_id, first_run_id, history_revision, None, || {});
    }

    /// Installs already-prepared read resources in the Boundary's publication
    /// order, `cwd` naming where the session moved to when it moved. The
    /// snapshot keeps where the session works until the hub serves another
    /// session. The callback must only swap pointers, never await or call
    /// this hub.
    pub fn reset_with<T>(
        &self,
        session_id: Option<SessionId>,
        first_run_id: u64,
        history_revision: u64,
        cwd: Option<PathBuf>,
        install: impl FnOnce() -> T,
    ) -> T {
        let mut state = lock(&self.0);
        let retired = install();
        if cwd.is_some() || state.snapshot.session_id != session_id {
            state.snapshot.cwd = cwd;
        }
        state.snapshot.session_id = session_id;
        state.snapshot.run_id = first_run_id;
        state.snapshot.first_run_id = first_run_id;
        state.snapshot.epoch = history_revision;
        state.snapshot.history_revision = history_revision;
        state.snapshot.sequence += 1;
        let event = SessionEvent::Boundary(state.snapshot());
        state.broadcast(event);
        retired
    }

    /// Takes up `snapshot` whole, as a front end's copy of a session does at a boundary its host
    /// opened, and has every subscriber that hears boundaries hear it. `held` is the host's
    /// sequence this hub last took an event at: what the front end published here since moves
    /// the snapshot's sequences past it, so they never run back.
    pub fn install(&self, mut snapshot: SessionSnapshot, held: u64) {
        let mut state = lock(&self.0);
        let shift = state.snapshot.sequence.saturating_sub(held);
        snapshot.sequence += shift;
        if let Some(boundary) = &mut snapshot.run_boundary {
            boundary.sequence += shift;
        }
        state.snapshot = snapshot;
        let event = SessionEvent::Boundary(state.snapshot());
        state.broadcast(event);
    }

    pub fn publish(&self, envelope: Envelope) -> Result<(), Box<SendError<Envelope>>> {
        let mut state = lock(&self.0);
        if state.closed {
            return Err(Box::new(SendError(envelope)));
        }
        if let Some(observer) = &state.observer {
            observer(&envelope);
        }
        let snapshot = &mut state.snapshot;
        let main = envelope.run_id >= snapshot.first_run_id
            && envelope.run_id < LEARNING_EVENT_RUN_ID
            && envelope.subagent.is_none()
            && envelope.task.is_none()
            && envelope.workflow.is_none();
        if main {
            snapshot.run_id = snapshot.run_id.max(envelope.run_id);
            if let AgentEvent::CompactionDone { rewrite_generation } = &envelope.event {
                snapshot.epoch = *rewrite_generation;
                snapshot.history_revision = *rewrite_generation;
            }
        }
        snapshot.sequence += 1;
        let envelope = Arc::new(envelope);
        if main && RunBoundary::marks(&envelope.event) {
            snapshot.run_boundary = Some(Box::new(RunBoundary {
                sequence: snapshot.sequence,
                envelope: Arc::clone(&envelope),
            }));
        }
        snapshot.state.observe(&envelope);
        let event = SessionEvent::Envelope(SequencedEnvelope {
            sequence: snapshot.sequence,
            epoch: snapshot.epoch,
            envelope,
        });
        state.broadcast(event);
        Ok(())
    }

    /// Publishes `span` as the main agent's, in the run the session is in.
    pub(crate) fn mark_commission(&self, span: CommissionSpan) {
        let run_id = lock(&self.0).snapshot.run_id;
        let marker = Envelope {
            event: AgentEvent::CommissionSpan(Box::new(span)),
            subagent: None,
            run_id,
            workflow: None,
            task: None,
        };
        if self.publish(marker).is_err() {
            warn!(commission = %span.commission, kind = %span.kind, "commission marker not published: the session's events closed");
        }
    }

    pub fn close(&self) {
        let mut state = lock(&self.0);
        state.closed = true;
        state.subscribers.clear();
    }
}

impl State {
    fn broadcast(&mut self, event: SessionEvent) {
        self.subscribers.retain_mut(|subscriber| match subscriber {
            Subscriber::Native {
                sender,
                boundaries,
                alarm,
                escalated,
                backlog: limits,
            } => {
                if !*boundaries && matches!(event, SessionEvent::Boundary(_)) {
                    return !sender.is_disconnected();
                }
                let ceiling = limits.ceiling.load(Ordering::Relaxed);
                if sender.len() >= ceiling {
                    limits.resync.store(true, Ordering::Relaxed);
                    warn!(
                        backlog = sender.len(),
                        ceiling,
                        sequence = event.sequence(),
                        "native session subscriber reached its backlog ceiling, cut to a resync"
                    );
                    return false;
                }
                if sender.send(event.clone()).is_err() {
                    return false;
                }
                let backlog = sender.len();
                if backlog > LOCAL_BACKLOG_ALARM && !*alarm {
                    warn!(
                        backlog,
                        threshold = LOCAL_BACKLOG_ALARM,
                        "native session subscriber backlog exceeds memory alarm threshold"
                    );
                }
                *alarm = backlog > LOCAL_BACKLOG_ALARM;
                let escalation = limits.escalation.load(Ordering::Relaxed);
                if backlog > escalation && !*escalated {
                    warn!(
                        backlog,
                        threshold = escalation,
                        ceiling,
                        "native session subscriber backlog exceeds its escalation threshold"
                    );
                }
                *escalated = backlog > escalation;
                true
            }
            Subscriber::Remote {
                sender,
                pending_bytes,
                budget,
                encoder,
            } => {
                if sender.is_disconnected() {
                    return false;
                }
                let encoded = {
                    let mut pending = lock(pending_bytes);
                    let encoded = encode(encoder.as_ref(), &event, budget.saturating_sub(*pending));
                    if let Some(bytes) = &encoded {
                        *pending += bytes.len();
                    }
                    encoded
                };
                let Some(bytes) = encoded else {
                    let _ = sender.send(RemoteEvent::Resync {
                        sequence: event.sequence(),
                    });
                    return false;
                };
                let unwritten = Arc::new(Unwritten {
                    pending: Arc::clone(pending_bytes),
                    bytes: bytes.len(),
                });
                sender
                    .send(RemoteEvent::Envelope(RemoteEnvelope {
                        sequence: event.sequence(),
                        epoch: event.epoch(),
                        bytes: bytes.into(),
                        _unwritten: unwritten,
                    }))
                    .is_ok()
            }
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn encode(encoder: &dyn EventEncoder, event: &SessionEvent, limit: usize) -> Option<Vec<u8>> {
    struct BoundedOutput {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for BoundedOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = BoundedOutput {
        bytes: Vec::new(),
        limit,
    };
    encoder.encode(event, &mut output).ok()?;
    (!output.bytes.is_empty()).then_some(output.bytes)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::iter;
    use std::path::PathBuf;
    use std::sync::{Arc, Barrier};
    use std::thread;

    use caudra_providers::TokenUsage;
    use caudra_storage::id::SessionId;
    use serde::Serialize;
    use test_case::test_case;

    use super::{
        BacklogLimits, EventEncoder, LOCAL_BACKLOG_ALARM, NativeSubscription, RemoteEvent,
        SequencedEnvelope, SessionEvent, SessionEvents,
    };
    use crate::session::control::QueueListing;
    use crate::session::{SessionSnapshot, SessionStateChange};
    use crate::types::HOST_EVENT_RUN_ID;
    use crate::{
        AgentEvent, BufferSnapshot, DoneReason, Envelope, QueueDelivery, SharedBuf, SnapshotLine,
        editable_queue,
    };

    const EVENT_COUNT: u64 = 256;
    const INITIAL_REVISION: u64 = 7;
    const NEXT_REVISION: u64 = 8;
    const FIRST_RUN: u64 = 10;
    const NEXT_RUN: u64 = 11;
    const TEXT: &str = "native session event";
    const REMOTE_BUDGET: usize = 65_536;
    const MOVED_TO: &str = "/projects/main";
    const GAP_OR_DUPLICATE: &str = "an attach must see every event after its snapshot, once";
    const MIRROR_DIVERGED: &str = "a snapshot folded with the events after it must match the hub";
    const STALL_LIMITS: BacklogLimits = BacklogLimits {
        escalation: 2,
        ceiling: 4,
    };
    const CUT_BELOW_CEILING: &str = "a reader below its ceiling must keep its subscription";
    const LIMITS_LOST: &str = "a resubscription must keep the limits of the one it replaces";
    const BOUNDARY_MISSED: &str = "the snapshot must keep where the main run last ended";
    /// Room for the longer sequences of later events beside the first event's encoding.
    const DIGIT_SLACK: usize = 8;
    const WRITER_CUT: &str = "a link that writes every event it takes must never be cut";
    const QUEUE_LOST: &str = "an installed snapshot must keep the queue its host listed";
    const RAN_BACK: &str = "an installed snapshot must follow what the front end published";
    const STALLED_LINK_KEPT: &str =
        "a link holding its budget unwritten must be cut to a resync at the next event";

    #[test]
    fn an_installed_snapshot_keeps_its_queue_and_never_runs_the_sequence_back() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        hub.publish(envelope(FIRST_RUN)).unwrap();
        hub.publish(envelope(FIRST_RUN)).unwrap();
        let queue = Some(Box::new(QueueListing {
            revision: NEXT_REVISION,
            delivery: QueueDelivery::default(),
            entries: Vec::new(),
        }));
        let installed = SessionSnapshot {
            sequence: 1,
            queue: queue.clone(),
            ..SessionSnapshot::default()
        };
        hub.install(installed, 0);
        let snapshot = hub.snapshot();
        assert_eq!(snapshot.queue, queue, "{QUEUE_LOST}");
        assert_eq!(snapshot.sequence, 3, "{RAN_BACK}");
    }

    #[test]
    fn queue_revision_follows_mutations_claims_and_replacement() {
        let (queue, receiver) = editable_queue();
        let hub = SessionEvents::new(SessionSnapshot::default());
        assert_eq!(hub.snapshot().queue_revision, None);
        hub.track_queue(queue.revision());
        let before = hub.snapshot().queue_revision.unwrap();
        let id = queue.push(TEXT);
        let queued = hub.subscribe().snapshot.queue_revision.unwrap();
        assert!(queued > before);
        assert_eq!(
            hub.subscribe_remote(REMOTE_BUDGET, Arc::new(Json))
                .snapshot
                .queue_revision,
            Some(queued)
        );
        assert_eq!(receiver.claim_front_matching(|_| true), vec![(id, TEXT)]);
        let claimed = hub.snapshot().queue_revision.unwrap();
        assert!(claimed > queued);
        let (replacement, _) = editable_queue::<()>();
        hub.track_queue(replacement.revision());
        assert!(hub.snapshot().queue_revision.unwrap() > claimed);
    }

    struct Json;

    impl EventEncoder for Json {
        fn encode(&self, event: &SessionEvent, output: &mut dyn Write) -> io::Result<()> {
            let event = match event {
                SessionEvent::Envelope(event) => event,
                SessionEvent::Boundary(snapshot) => {
                    return serde_json::to_writer(
                        output,
                        &serde_json::json!({
                            "sequence": snapshot.sequence,
                            "epoch": snapshot.epoch,
                            "session_id": snapshot.session_id,
                            "first_run_id": snapshot.first_run_id,
                            "history_revision": snapshot.history_revision,
                        }),
                    )
                    .map_err(io::Error::other);
                }
            };
            #[derive(Serialize)]
            struct Projection<'a> {
                sequence: u64,
                epoch: u64,
                envelope: &'a Envelope,
                #[serde(skip_serializing_if = "Option::is_none")]
                live: Option<BufferSnapshot>,
            }
            serde_json::to_writer(
                output,
                &Projection {
                    sequence: event.sequence,
                    epoch: event.epoch,
                    envelope: &event.envelope,
                    live: match &event.envelope.event {
                        AgentEvent::LiveToolBuf { body, .. } => Some(body.take()),
                        _ => None,
                    },
                },
            )
            .map_err(io::Error::other)
        }
    }

    fn encoded_len(event: &SequencedEnvelope) -> usize {
        let mut bytes = Vec::new();
        Json.encode(&SessionEvent::Envelope(event.clone()), &mut bytes)
            .unwrap();
        bytes.len()
    }

    fn encoded_len_at(sequence: u64) -> usize {
        encoded_len(&SequencedEnvelope {
            sequence,
            epoch: 0,
            envelope: Arc::new(envelope(FIRST_RUN)),
        })
    }

    fn envelope(run_id: u64) -> Envelope {
        Envelope {
            event: AgentEvent::TextDelta { text: TEXT.into() },
            subagent: None,
            run_id,
            workflow: None,
            task: None,
        }
    }

    /// A subscription beside the first gets every event the first still held, then the same
    /// events the first gets, and the first keeps all of them too.
    #[test_case(0; "nothing_held")]
    #[test_case(3; "events_held")]
    fn a_subscription_beside_the_first_misses_nothing_the_first_holds(held: u64) {
        let (sender, hub, mut first) = SessionEvents::channel(SessionSnapshot::default());
        for _ in 0..held {
            sender.send(envelope(FIRST_RUN)).unwrap();
        }
        let beside = hub.subscribe_beside(&mut first);
        sender.send(envelope(FIRST_RUN)).unwrap();
        hub.reset(None, NEXT_RUN, NEXT_REVISION);
        sender.send(envelope(NEXT_RUN)).unwrap();

        let sequences = |subscription: &NativeSubscription| {
            iter::from_fn(|| subscription.try_recv_event().ok())
                .map(|event| event.sequence())
                .collect::<Vec<_>>()
        };
        let boundary = held + 2;
        let expected: Vec<u64> = (1..=held + 1).chain([boundary + 1]).collect();
        assert_eq!(sequences(&first), expected);
        assert_eq!(sequences(&beside), expected);
        assert_eq!(beside.snapshot.sequence, first.snapshot.sequence);
    }

    #[test_case(1; "one_event")]
    #[test_case(EVENT_COUNT; "many_events")]
    fn broadcasts_in_order_to_independent_subscribers(count: u64) {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let first = hub.subscribe();
        let second = hub.subscribe();
        for run in 1..=count {
            hub.publish(envelope(run)).unwrap();
        }
        for sequence in 1..=count {
            let a = first.try_recv_sequenced().unwrap();
            let b = second.try_recv_sequenced().unwrap();
            assert_eq!(a.sequence, sequence);
            assert_eq!(b.sequence, sequence);
            assert_eq!(a.envelope.run_id, sequence);
            assert!(Arc::ptr_eq(&a.envelope, &b.envelope));
        }
        assert!(first.is_empty());
        assert!(second.is_empty());
    }

    #[test]
    fn concurrent_attach_has_no_gap_or_duplicate() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        hub.publish(envelope(1)).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let publisher = thread::spawn({
            let hub = hub.clone();
            let barrier = Arc::clone(&barrier);
            move || {
                barrier.wait();
                for run in 2..=EVENT_COUNT {
                    hub.publish(envelope(run)).unwrap();
                }
            }
        });
        barrier.wait();
        let attached = hub.subscribe();
        publisher.join().unwrap();
        hub.publish(envelope(EVENT_COUNT + 1)).unwrap();
        assert_eq!(attached.snapshot.sequence, attached.snapshot.run_id);
        for sequence in (attached.snapshot.sequence + 1)..=(EVENT_COUNT + 1) {
            let event = attached.try_recv_sequenced().unwrap();
            assert_eq!(event.sequence, sequence);
            assert_eq!(event.envelope.run_id, sequence);
        }
        assert!(attached.is_empty());
    }

    fn titled(run_id: u64) -> Envelope {
        Envelope {
            event: SessionStateChange::Title {
                title: run_id.to_string(),
            }
            .into(),
            ..envelope(run_id)
        }
    }

    #[test]
    fn an_attach_snapshot_and_the_events_after_it_agree_under_a_concurrent_publisher() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let watcher = hub.subscribe();
        let barrier = Arc::new(Barrier::new(2));
        let publisher = thread::spawn({
            let hub = hub.clone();
            let barrier = Arc::clone(&barrier);
            move || {
                barrier.wait();
                for run in 1..=EVENT_COUNT {
                    let event = if run % 2 == 0 {
                        titled(run)
                    } else {
                        envelope(run)
                    };
                    hub.publish(event).unwrap();
                }
            }
        });
        barrier.wait();
        let attached = hub.subscribe();
        publisher.join().unwrap();

        let mut mirror = attached.snapshot.state.clone();
        let mut sequence = attached.snapshot.sequence;
        while let Ok(event) = attached.try_recv_sequenced() {
            sequence += 1;
            assert_eq!(event.sequence, sequence, "{GAP_OR_DUPLICATE}");
            mirror.observe(&event.envelope);
        }
        assert_eq!(sequence, EVENT_COUNT, "{GAP_OR_DUPLICATE}");
        assert_eq!(mirror, hub.snapshot().state, "{MIRROR_DIVERGED}");
        assert_eq!(mirror.title, Some(EVENT_COUNT.to_string()));
        let titles = iter::from_fn(|| watcher.try_recv().ok())
            .filter(|envelope| matches!(envelope.event, AgentEvent::SessionState(_)))
            .count();
        assert_eq!(titles as u64, EVENT_COUNT / 2, "{GAP_OR_DUPLICATE}");
    }

    #[test]
    fn slow_native_reader_survives_the_memory_alarm() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let slow = hub.subscribe();
        let fast = hub.subscribe();
        let count = LOCAL_BACKLOG_ALARM + 1;
        for index in 1..=count {
            hub.publish(envelope(index as u64)).unwrap();
            assert_eq!(fast.try_recv_sequenced().unwrap().sequence, index as u64);
        }
        assert_eq!(slow.len(), count);
        for index in 1..=count {
            assert_eq!(slow.try_recv_sequenced().unwrap().sequence, index as u64);
        }
        assert!(!slow.is_disconnected());
    }

    #[test]
    fn a_tab_reader_flags_its_lag_and_keeps_every_event_below_its_ceiling() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let tab = hub.subscribe_envelopes();
        tab.bound(&STALL_LIMITS);
        for run in 1..=STALL_LIMITS.escalation as u64 {
            hub.publish(envelope(run)).unwrap();
        }
        assert!(!tab.lagging());
        hub.publish(envelope(NEXT_RUN)).unwrap();
        assert!(tab.lagging());
        let held = STALL_LIMITS.escalation as u64 + 1;
        for sequence in 1..=held {
            assert_eq!(tab.try_recv_sequenced().unwrap().sequence, sequence);
        }
        assert!(!tab.lagging());
        assert!(!tab.resynced(), "{CUT_BELOW_CEILING}");
        assert!(!tab.is_disconnected(), "{CUT_BELOW_CEILING}");
    }

    #[test]
    fn a_stalled_tab_reader_is_cut_at_its_ceiling_and_the_others_lose_nothing() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let mut stalled = hub.subscribe_envelopes();
        stalled.bound(&STALL_LIMITS);
        let healthy = hub.subscribe_beside(&mut stalled);
        let watcher = hub.subscribe();
        let published = STALL_LIMITS.ceiling as u64 * 2;
        for run in 1..=published {
            hub.publish(envelope(run)).unwrap();
            assert_eq!(healthy.try_recv_sequenced().unwrap().sequence, run);
        }

        assert!(stalled.resynced());
        assert!(stalled.is_disconnected());
        assert_eq!(stalled.len(), STALL_LIMITS.ceiling);
        let watched: Vec<u64> = iter::from_fn(|| watcher.try_recv_sequenced().ok())
            .map(|event| event.sequence)
            .collect();
        assert_eq!(watched, (1..=published).collect::<Vec<_>>());

        let reloaded = hub.resubscribe(&stalled);
        assert_eq!(reloaded.snapshot.sequence, published);
        assert!(!reloaded.resynced());
        for run in published + 1..=published + STALL_LIMITS.ceiling as u64 + 1 {
            hub.publish(envelope(run)).unwrap();
        }
        assert!(reloaded.resynced(), "{LIMITS_LOST}");
    }

    #[test]
    fn the_snapshot_keeps_the_main_runs_last_boundary_and_a_reader_what_it_took() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let reader = hub.subscribe_envelopes();
        let done = Envelope {
            event: AgentEvent::Done {
                usage: TokenUsage::default(),
                num_turns: 1,
                reason: DoneReason::EndTurn,
            },
            ..envelope(FIRST_RUN)
        };
        hub.publish(done).unwrap();
        hub.publish(envelope(FIRST_RUN)).unwrap();
        hub.publish(Envelope {
            run_id: HOST_EVENT_RUN_ID,
            ..envelope(FIRST_RUN)
        })
        .unwrap();

        let boundary = hub.snapshot().run_boundary.expect(BOUNDARY_MISSED);
        assert_eq!(boundary.sequence, 1);
        assert!(matches!(boundary.envelope.event, AgentEvent::Done { .. }));
        assert_eq!(reader.read(), 0);
        reader.try_recv_event().unwrap();
        reader.try_recv_event().unwrap();
        assert_eq!(reader.read(), 2);
        assert_eq!(hub.resubscribe(&reader).read(), 3);
    }

    #[test_case(0; "no_credit")]
    #[test_case(1; "one_envelope")]
    fn remote_overflow_sends_one_resync_and_allows_reattach(capacity: usize) {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let bytes = encoded_len(&SequencedEnvelope {
            sequence: 1,
            epoch: 0,
            envelope: Arc::new(envelope(1)),
        });
        let remote = hub.subscribe_remote(bytes * capacity, Arc::new(Json));
        hub.publish(envelope(1)).unwrap();
        hub.publish(envelope(2)).unwrap();
        if capacity != 0 {
            assert!(matches!(
                remote.try_recv().unwrap(),
                RemoteEvent::Envelope(_)
            ));
        }
        assert!(matches!(
            remote.try_recv().unwrap(),
            RemoteEvent::Resync { .. }
        ));
        assert!(matches!(
            remote.try_recv(),
            Err(flume::TryRecvError::Disconnected)
        ));
        let reattached = hub.subscribe_remote(bytes, Arc::new(Json));
        assert_eq!(reattached.snapshot.sequence, 2);
        hub.publish(envelope(3)).unwrap();
        let RemoteEvent::Envelope(event) = reattached.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(event.sequence, 3);
        assert!(matches!(
            reattached.try_recv(),
            Err(flume::TryRecvError::Empty)
        ));
    }

    #[test]
    fn receiving_remote_events_restores_byte_credit() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let bytes = encoded_len(&SequencedEnvelope {
            sequence: 1,
            epoch: 0,
            envelope: Arc::new(envelope(1)),
        });
        let remote = hub.subscribe_remote(bytes, Arc::new(Json));
        for run in 1..=2 {
            hub.publish(envelope(run)).unwrap();
            assert!(matches!(
                remote.try_recv().unwrap(),
                RemoteEvent::Envelope(_)
            ));
        }
    }

    /// A link that takes each event and writes it before the next keeps its whole stream within
    /// a budget of about one event.
    #[test]
    fn a_link_that_writes_what_it_takes_loses_nothing() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let remote = hub.subscribe_remote(encoded_len_at(1) + DIGIT_SLACK, Arc::new(Json));
        let mut written = Vec::new();
        for _ in 0..EVENT_COUNT {
            hub.publish(envelope(FIRST_RUN)).unwrap();
            match remote.try_recv().unwrap() {
                RemoteEvent::Envelope(event) => written.push(event.sequence),
                RemoteEvent::Resync { sequence } => panic!("{WRITER_CUT} at {sequence}"),
            }
        }
        assert_eq!(
            written,
            (1..=EVENT_COUNT).collect::<Vec<_>>(),
            "{WRITER_CUT}"
        );
    }

    /// A link that takes events but never writes them, as one stalled on the network, is cut
    /// to a resync once what it holds unwritten reaches its budget, as a link that stopped
    /// reading is.
    #[test]
    fn a_link_that_never_writes_what_it_takes_is_cut_to_a_resync() {
        let held = 2;
        let hub = SessionEvents::new(SessionSnapshot::default());
        let remote = hub.subscribe_remote(encoded_len_at(1) * held + DIGIT_SLACK, Arc::new(Json));
        let mut unwritten = Vec::new();
        for _ in 0..=held {
            hub.publish(envelope(FIRST_RUN)).unwrap();
            unwritten.push(remote.try_recv().unwrap());
        }
        let cut = unwritten.pop();
        assert!(
            matches!(cut, Some(RemoteEvent::Resync { sequence }) if sequence == held as u64 + 1),
            "{STALLED_LINK_KEPT}: {cut:?}"
        );
        assert!(
            unwritten
                .iter()
                .all(|event| matches!(event, RemoteEvent::Envelope(_))),
            "{STALLED_LINK_KEPT}"
        );
    }

    #[test]
    fn remote_backlog_retains_encoded_bytes_not_live_native_buffers() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let remote = hub.subscribe_remote(REMOTE_BUDGET, Arc::new(Json));
        let buffer = Arc::new(SharedBuf::new());
        buffer.append(SnapshotLine::plain(TEXT.into()));
        let mut event = envelope(FIRST_RUN);
        event.event = AgentEvent::LiveToolBuf {
            id: TEXT.into(),
            body: Arc::clone(&buffer),
        };
        hub.publish(event).unwrap();
        assert_eq!(Arc::strong_count(&buffer), 1);
        buffer.append(SnapshotLine::plain(TEXT.into()));
        let RemoteEvent::Envelope(event) = remote.try_recv().unwrap() else {
            panic!()
        };
        assert!(event.bytes.len() <= REMOTE_BUDGET);
        let json: serde_json::Value = serde_json::from_slice(&event.bytes).unwrap();
        assert_eq!(json["sequence"], event.sequence);
        assert_eq!(json["epoch"], event.epoch);
        assert_eq!(json["live"]["lines"].as_array().unwrap().len(), 1);
    }

    #[test_case(TEXT.len(), false; "caller_projection")]
    #[test_case(TEXT.len() - 1, false; "projection_exceeds_budget")]
    #[test_case(TEXT.len(), true; "projection_failed")]
    fn caller_encoder_controls_bytes_and_failure_resyncs(budget: usize, fail: bool) {
        struct Projection(bool);
        impl EventEncoder for Projection {
            fn encode(&self, _: &SessionEvent, output: &mut dyn Write) -> io::Result<()> {
                if self.0 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                output.write_all(TEXT.as_bytes())
            }
        }
        let hub = SessionEvents::new(SessionSnapshot::default());
        let remote = hub.subscribe_remote(budget, Arc::new(Projection(fail)));
        let local = hub.subscribe();
        hub.publish(envelope(FIRST_RUN)).unwrap();
        let received = remote.try_recv().unwrap();
        if !fail && budget == TEXT.len() {
            let RemoteEvent::Envelope(event) = received else {
                panic!()
            };
            assert_eq!(event.bytes.as_ref(), TEXT.as_bytes());
        } else {
            assert!(matches!(received, RemoteEvent::Resync { sequence: 1 }));
            assert!(matches!(
                remote.try_recv(),
                Err(flume::TryRecvError::Disconnected)
            ));
        }
        assert_eq!(
            local.try_recv_sequenced().unwrap().envelope.run_id,
            FIRST_RUN
        );
    }

    #[test]
    fn empty_encoding_cannot_build_an_unaccounted_remote_backlog() {
        struct Empty;
        impl EventEncoder for Empty {
            fn encode(&self, _: &SessionEvent, _: &mut dyn Write) -> io::Result<()> {
                Ok(())
            }
        }
        let hub = SessionEvents::new(SessionSnapshot::default());
        let remote = hub.subscribe_remote(0, Arc::new(Empty));
        hub.publish(envelope(FIRST_RUN)).unwrap();
        assert!(matches!(
            remote.try_recv().unwrap(),
            RemoteEvent::Resync { sequence: 1 }
        ));
        assert!(matches!(
            remote.try_recv(),
            Err(flume::TryRecvError::Disconnected)
        ));
    }

    /// A subscription that catches up on boundaries after the session opened one hears that one
    /// first, one that heard it in order hears it once, and one that only hears from now on
    /// never hears it.
    #[test]
    fn a_subscription_catching_up_on_boundaries_hears_the_one_it_missed() {
        let hub = SessionEvents::new(SessionSnapshot {
            run_id: FIRST_RUN,
            first_run_id: FIRST_RUN,
            ..SessionSnapshot::default()
        });
        let mut late = hub.subscribe_envelopes();
        let mut early = hub.subscribe_envelopes();
        let mut deaf = hub.subscribe_envelopes();
        hub.catch_up_on_boundaries(&mut early);
        hub.reset(None, NEXT_RUN, NEXT_REVISION);
        hub.catch_up_on_boundaries(&mut late);
        hub.catch_up_on_boundaries(&mut early);
        hub.hear_boundaries(&mut deaf);
        assert!(deaf.try_recv_event().is_err());

        for subscription in [late, early] {
            let Ok(SessionEvent::Boundary(boundary)) = subscription.try_recv_event() else {
                panic!("the subscription never heard the boundary");
            };
            assert_eq!(boundary.first_run_id, NEXT_RUN);
            assert!(subscription.try_recv_event().is_err());
        }
    }

    #[test]
    fn respawn_fence_preserves_subscription_and_compaction_epoch() {
        let (sender, hub, original) = SessionEvents::channel(SessionSnapshot {
            run_id: FIRST_RUN,
            first_run_id: FIRST_RUN,
            epoch: INITIAL_REVISION,
            history_revision: INITIAL_REVISION,
            ..SessionSnapshot::default()
        });
        sender.send(envelope(FIRST_RUN)).unwrap();
        hub.reset(None, NEXT_RUN, NEXT_REVISION);
        let attached = hub.subscribe();
        assert_eq!(attached.snapshot.first_run_id, NEXT_RUN);
        assert_eq!(attached.snapshot.history_revision, NEXT_REVISION);
        let mut stale = envelope(FIRST_RUN);
        stale.event = AgentEvent::CompactionDone {
            rewrite_generation: INITIAL_REVISION,
        };
        sender.send(stale).unwrap();
        sender.send(envelope(HOST_EVENT_RUN_ID)).unwrap();
        assert_eq!(hub.snapshot().run_id, NEXT_RUN);
        assert_eq!(hub.snapshot().epoch, NEXT_REVISION);
        sender.send(envelope(NEXT_RUN)).unwrap();
        assert_eq!(
            original.try_recv_sequenced().unwrap().epoch,
            INITIAL_REVISION
        );
        for sequence in 3..=5 {
            let old = original.try_recv_sequenced().unwrap();
            let new = attached.try_recv_sequenced().unwrap();
            assert_eq!(old.sequence, sequence);
            assert_eq!(new.sequence, sequence);
            assert_eq!(new.epoch, NEXT_REVISION);
        }
    }

    #[test_case(false; "same_session_respawn")]
    #[test_case(true; "changed_session")]
    fn reset_publishes_one_ordered_boundary_and_matching_attach_snapshot(changed_session: bool) {
        let previous_session = SessionId::generate();
        let next_session = if changed_session {
            SessionId::generate()
        } else {
            previous_session
        };
        let (sender, hub, envelopes) = SessionEvents::channel(SessionSnapshot {
            session_id: Some(previous_session),
            run_id: FIRST_RUN,
            first_run_id: FIRST_RUN,
            epoch: INITIAL_REVISION,
            history_revision: INITIAL_REVISION,
            ..SessionSnapshot::default()
        });
        let observer = hub.subscribe();
        let remote = hub.subscribe_remote(REMOTE_BUDGET, Arc::new(Json));
        sender.send(envelope(FIRST_RUN)).unwrap();
        hub.reset(Some(next_session), NEXT_RUN, NEXT_REVISION);
        let late = hub.subscribe();
        sender.send(envelope(NEXT_RUN)).unwrap();

        let SessionEvent::Envelope(before) = observer.try_recv_event().unwrap() else {
            panic!()
        };
        let SessionEvent::Boundary(boundary) = observer.try_recv_event().unwrap() else {
            panic!()
        };
        let SessionEvent::Envelope(after) = observer.try_recv_event().unwrap() else {
            panic!()
        };
        assert_eq!(before.envelope.run_id, FIRST_RUN);
        assert_eq!(boundary.sequence, before.sequence + 1);
        assert_eq!(boundary.session_id, Some(next_session));
        assert_eq!(boundary.first_run_id, NEXT_RUN);
        assert_eq!(boundary.epoch, NEXT_REVISION);
        assert_eq!(late.snapshot, boundary);
        assert_eq!(after.sequence, boundary.sequence + 1);
        assert_eq!(after.envelope.run_id, NEXT_RUN);
        assert_eq!(late.try_recv_event().unwrap().sequence(), after.sequence);
        assert!(observer.is_empty());
        assert!(late.is_empty());

        assert_eq!(envelopes.len(), 2);
        assert_eq!(envelopes.try_recv().unwrap().run_id, FIRST_RUN);
        assert_eq!(envelopes.try_recv().unwrap().run_id, NEXT_RUN);
        assert!(envelopes.is_empty());

        remote.try_recv().unwrap();
        let RemoteEvent::Envelope(encoded) = remote.try_recv().unwrap() else {
            panic!()
        };
        let decoded: serde_json::Value = serde_json::from_slice(&encoded.bytes).unwrap();
        assert_eq!(decoded["sequence"], boundary.sequence);
        assert_eq!(decoded["session_id"], serde_json::json!(next_session));
        assert_eq!(decoded["first_run_id"], NEXT_RUN);
        assert_eq!(decoded["epoch"], NEXT_REVISION);
    }

    /// A boundary that moves nothing keeps where the session last moved,
    /// so a reader at any later boundary knows where it works, until the
    /// hub serves another session.
    #[test_case(false, Some(MOVED_TO); "same_session_keeps_the_move")]
    #[test_case(true, None; "another_session_forgets_it")]
    fn a_boundary_keeps_where_the_session_last_moved(other_session: bool, kept: Option<&str>) {
        let session = Some(SessionId::generate());
        let hub = SessionEvents::new(SessionSnapshot {
            session_id: session,
            ..SessionSnapshot::default()
        });
        hub.reset_with(
            session,
            FIRST_RUN,
            INITIAL_REVISION,
            Some(MOVED_TO.into()),
            || {},
        );
        let next = if other_session {
            Some(SessionId::generate())
        } else {
            session
        };

        hub.reset(next, NEXT_RUN, NEXT_REVISION);

        assert_eq!(hub.snapshot().cwd, kept.map(PathBuf::from));
    }

    #[test]
    fn compaction_event_belongs_to_the_new_epoch() {
        let hub = SessionEvents::new(SessionSnapshot::default());
        let subscriber = hub.subscribe();
        let mut event = envelope(FIRST_RUN);
        event.event = AgentEvent::CompactionDone {
            rewrite_generation: INITIAL_REVISION,
        };
        hub.publish(event).unwrap();
        assert_eq!(
            subscriber.try_recv_sequenced().unwrap().epoch,
            INITIAL_REVISION
        );
        assert_eq!(hub.subscribe().snapshot.history_revision, INITIAL_REVISION);
    }

    #[test]
    fn last_publisher_closes_subscribers_but_not_before_their_backlog() {
        let (sender, hub, subscription) = SessionEvents::channel(SessionSnapshot::default());
        let weak = sender.downgrade();
        let other = sender.clone();
        sender.send(envelope(1)).unwrap();
        drop(sender);
        assert!(weak.upgrade().is_some());
        drop(other);
        assert!(weak.upgrade().is_none());
        assert_eq!(subscription.try_recv_sequenced().unwrap().sequence, 1);
        assert!(subscription.is_disconnected());
        assert!(hub.subscribe().is_disconnected());
    }

    /// What a client sends beside the session reaches every subscriber under its run, and the
    /// session's events stay open once the client lets go of the sender, until the session's own
    /// sender is gone, which the client's cannot keep alive.
    #[test]
    fn a_client_sends_under_its_run_and_never_closes_the_events() {
        let (session, hub, subscription) = SessionEvents::channel(SessionSnapshot::default());
        let client = hub.sender(NEXT_RUN);
        let kept = client.downgrade();

        client
            .send(AgentEvent::TextDelta { text: TEXT.into() })
            .unwrap();
        drop(client);
        session.send(envelope(FIRST_RUN)).unwrap();
        let heard = [
            subscription.try_recv().unwrap(),
            subscription.try_recv().unwrap(),
        ];
        drop(session);
        let after_close = kept
            .upgrade()
            .unwrap()
            .send(AgentEvent::TextDelta { text: TEXT.into() });

        assert_eq!(heard.map(|envelope| envelope.run_id), [NEXT_RUN, FIRST_RUN]);
        assert!(after_close.is_err());
        assert!(subscription.is_disconnected());
    }
}
