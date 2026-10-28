//! The terminal's side of following. The event loop hands each event of a
//! held session to [`FollowClient::observe`], which costs one atomic load
//! for a delta while no server runs, and otherwise a bounded copy and a
//! `try_send`. A thread of its own finds the server, connects, and writes;
//! whatever it cannot keep up with is dropped and sent as a gap, so the
//! event loop never waits on the server.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::Shutdown;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use caudra_providers::{HistoryItem, HistoryItemKind};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::serve_record::serve_record_path;
use caudra_storage::sessions::own_sessions;
use flume::{Receiver, Selector, Sender};

use super::connect::{self, Stream, Within};
use super::{
    Epoch, FOLLOW_PROTOCOL_VERSION, FrameError, InFlight, MAX_DELTA_BYTES, MAX_HELD_SESSIONS,
    MAX_TOOL_OUTPUT_BYTES, Prompt, ServerFrame, StreamEvent, TerminalFrame, encode_frame, head,
    opening_prompts, read_frame, tail,
};
use crate::agent::SharedHistory;
use crate::types::{AgentEvent, DoneReason};

/// How often a terminal holding a session looks for a server, reading only
/// the state directory's `serve.json`.
pub const SERVE_DISCOVERY_INTERVAL: Duration = Duration::from_secs(3);
const RECONNECT_FIRST: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// The events the event loop may hand over before the writer takes them;
/// past it they drop, as a gap.
const QUEUED_EVENTS: usize = 4096;
/// The most what the event loop handed over may take before the writer
/// takes it; past it events drop, as a gap.
const QUEUED_BYTES: usize = 8 * 1024 * 1024;
/// How long writing one frame may take, however slowly the server reads,
/// before the connection is given up and opened again.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long connecting, the upgrade and the welcome may take together.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const ANSWERS: usize = 16;
const THREAD_NAME: &str = "caudra-follow";
/// The most of a saved history's newest items read for what storage now
/// holds of the turn kept in flight, far more than one turn shows.
const SAVED_ITEMS_READ: usize = 512;
static NEXT_LOAD: AtomicU64 = AtomicU64::new(1);

/// How long the client waits between attempts and on the server, which
/// tests shorten.
#[derive(Debug, Clone, Copy)]
pub struct FollowTiming {
    pub discovery: Duration,
    pub reconnect_first: Duration,
    pub reconnect_max: Duration,
    pub write_timeout: Duration,
    pub handshake: Duration,
}

impl Default for FollowTiming {
    fn default() -> Self {
        Self {
            discovery: SERVE_DISCOVERY_INTERVAL,
            reconnect_first: RECONNECT_FIRST,
            reconnect_max: RECONNECT_MAX,
            write_timeout: WRITE_TIMEOUT,
            handshake: HANDSHAKE_TIMEOUT,
        }
    }
}

/// What the event loop saw, before the writer names its message.
#[derive(Debug)]
enum Observation {
    Prompt(Prompt),
    Message(CaudraId),
    Text(String),
    Thinking(String),
    ToolStarted {
        id: String,
        name: String,
    },
    ToolOutput {
        id: String,
        output: String,
    },
    ToolEnded {
        id: String,
        failed: bool,
    },
    TurnEnded {
        cancelled: bool,
        error: Option<String>,
    },
    Saved(Box<Saved>),
}

/// What a save handed storage: how many items, and of its newest, the
/// messages and the calls whose results it holds.
#[derive(Debug, Default)]
struct Saved {
    items: u64,
    messages: HashSet<CaudraId>,
    results: HashSet<String>,
}

impl Saved {
    fn of(items: &[HistoryItem]) -> Self {
        let mut saved = Self {
            items: items.len() as u64,
            ..Self::default()
        };
        for item in items.iter().rev().take(SAVED_ITEMS_READ) {
            saved.messages.insert(item.group_id);
            if let HistoryItemKind::ToolResult { call_id, .. } = &item.kind {
                saved.results.insert(call_id.clone());
            }
        }
        saved
    }
}

impl Observation {
    /// What it holds that grows with what the turn says.
    fn bytes(&self) -> usize {
        match self {
            Self::Message(_) => 0,
            Self::Saved(saved) => saved.results.iter().map(String::len).sum(),
            Self::Prompt(Prompt { text, .. }) | Self::Text(text) | Self::Thinking(text) => {
                text.len()
            }
            Self::ToolStarted { id, name } => id.len() + name.len(),
            Self::ToolOutput { id, output } => id.len() + output.len(),
            Self::ToolEnded { id, .. } => id.len(),
            Self::TurnEnded { error, .. } => error.as_ref().map_or(0, String::len),
        }
    }

    /// Whether it shows something of the turn, which goes stale once the
    /// history is rewritten. A message starting shows nothing yet, and
    /// still names the deltas after it.
    fn shows(&self) -> bool {
        !matches!(
            self,
            Self::Message(_) | Self::TurnEnded { .. } | Self::Saved(_)
        )
    }
}

enum Queued {
    /// What was observed of a session, in the epoch it was observed in.
    Observed(CaudraId, Epoch, u64, Observation),
    Wake,
}

enum Answer {
    Followed(Vec<CaudraId>),
    Closed,
}

static FOLLOWING: OnceLock<FollowClient> = OnceLock::new();

/// Streams this process's held sessions to the running server from now on;
/// the first call starts it and later ones change nothing.
pub fn start_following(storage: &StateDir) -> &'static FollowClient {
    FOLLOWING.get_or_init(|| FollowClient::start(storage))
}

/// The process's client, once [`start_following`] started it.
pub fn following() -> Option<&'static FollowClient> {
    FOLLOWING.get()
}

/// The sessions this terminal holds now, which the worker asks after each
/// discovery interval and never on the event loop.
pub type Holdings = Box<dyn Fn() -> Vec<CaudraId> + Send>;

#[derive(Default)]
struct Shared {
    streaming: AtomicBool,
    dropped: AtomicBool,
    queued_bytes: AtomicUsize,
    closed: AtomicBool,
    /// Kept beside the queue rather than in it, so a rewrite no full queue
    /// has room to say still fences what was observed before it.
    marks: Mutex<HashMap<CaudraId, Mark>>,
}

impl Shared {
    fn marks(&self) -> MutexGuard<'_, HashMap<CaudraId, Mark>> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(all(test, unix))]
    fn epoch(&self, session: CaudraId) -> Epoch {
        self.marks()
            .get(&session)
            .map_or_else(Epoch::default, |mark| mark.epoch)
    }
}

/// The newest epoch of a session's history the client read, and when the
/// prompt it last streamed ahead of its turn happened.
#[derive(Clone, Default)]
struct Mark {
    epoch: Epoch,
    sent: Option<CaudraId>,
    /// Distinguishes reopened agents even when the stored epoch did not change.
    load: u64,
}

/// A session's turn as the writer keeps it, and the epoch it was kept in.
#[derive(Default)]
struct Kept {
    epoch: Epoch,
    load: u64,
    in_flight: InFlight,
}

pub struct FollowClient {
    queue: Sender<Queued>,
    shared: Arc<Shared>,
}

impl FollowClient {
    /// Streams the sessions this process holds in `storage` to the server
    /// its serve record names, while one runs.
    pub fn start(storage: &StateDir) -> Self {
        let record = serve_record_path(storage);
        let storage = storage.clone();
        Self::start_with(
            record,
            FollowTiming::default(),
            Box::new(move || own_sessions(&storage)),
        )
    }

    pub fn start_with(record: PathBuf, timing: FollowTiming, holdings: Holdings) -> Self {
        let (queue, queued) = flume::bounded(QUEUED_EVENTS);
        let shared = Arc::new(Shared::default());
        let worker = Worker {
            record,
            timing,
            queued,
            shared: Arc::clone(&shared),
            holdings,
            held: Vec::new(),
            looked: None,
            in_flight: HashMap::new(),
            announced: HashMap::new(),
        };
        if let Err(error) = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || worker.run())
        {
            tracing::warn!(%error, "no thread to follow sessions from the server");
        }
        Self { queue, shared }
    }

    /// Whether a server takes this terminal's events now.
    pub fn streaming(&self) -> bool {
        self.shared.streaming.load(Ordering::Acquire)
    }

    /// Starts observing a newly loaded agent for `session` at its stored epoch.
    pub fn began(&self, session: CaudraId, epoch: Epoch) {
        let mut marks = self.shared.marks();
        let mark = marks.entry(session).or_default();
        mark.epoch = epoch;
        mark.sent = None;
        mark.load = NEXT_LOAD.fetch_add(1, Ordering::Relaxed);
        drop(marks);
        let _ = self.queue.try_send(Queued::Wake);
    }

    /// Hands `event` of `session` to the writer while a server takes this
    /// terminal's events. Without one, only where the turn stands goes: its
    /// prompts, and each message and call as it starts and ends, so what a
    /// reconnect tells names the message streaming and the calls still
    /// running. A message or call that starts goes after the prompts the
    /// turn answers in `history`, so a browser shows them above it whenever
    /// storage holds them, each once. `epoch` is the one the agent produced
    /// `event` in, as it said, never what `history` reads as by now: once
    /// newer than the last, it fences what was observed before it, and drops
    /// the prompts kept in flight, which the rewrite gave new ids.
    pub fn observe(
        &self,
        session: CaudraId,
        event: &AgentEvent,
        history: Option<&SharedHistory>,
        epoch: Epoch,
    ) {
        let observed = {
            let mut marks = self.shared.marks();
            let mark = marks.entry(session).or_default();
            if epoch < mark.epoch {
                return;
            }
            mark.epoch = epoch;
            mark.clone()
        };
        let streaming = self.streaming();
        let observation = match event {
            AgentEvent::MessageStarted { id, .. } => Observation::Message(*id),
            AgentEvent::TextDelta { text } if streaming => {
                Observation::Text(head(text, MAX_DELTA_BYTES).to_owned())
            }
            AgentEvent::ThinkingDelta { text } if streaming => {
                Observation::Thinking(head(text, MAX_DELTA_BYTES).to_owned())
            }
            AgentEvent::ToolStart(start) => Observation::ToolStarted {
                id: start.id.clone(),
                name: start.tool.to_string(),
            },
            AgentEvent::ToolOutput { id, content } if streaming => Observation::ToolOutput {
                id: id.clone(),
                output: tail(content, MAX_TOOL_OUTPUT_BYTES).to_owned(),
            },
            AgentEvent::ToolDone(done) => Observation::ToolEnded {
                id: done.id.clone(),
                failed: done.is_error,
            },
            AgentEvent::Done { reason, .. } => Observation::TurnEnded {
                cancelled: *reason == DoneReason::Cancelled,
                error: None,
            },
            AgentEvent::Error { message } => Observation::TurnEnded {
                cancelled: false,
                error: Some(head(message, MAX_DELTA_BYTES).to_owned()),
            },
            AgentEvent::CompactionDone { .. } => {
                return self.observe_prompts(session, history, observed);
            }
            AgentEvent::SettingsChanged { .. } => return,
            _ => return,
        };
        let (prompts, newest) = if matches!(
            observation,
            Observation::Message(_) | Observation::ToolStarted { .. }
        ) {
            Self::prompts(history, &observed)
        } else {
            (Vec::new(), None)
        };
        let mut marks = self.shared.marks();
        let mark = marks.entry(session).or_default();
        if mark.load != observed.load || mark.epoch != observed.epoch {
            return;
        }
        mark.sent = newest.or(mark.sent);
        for prompt in prompts {
            self.push(session, Observation::Prompt(prompt), mark);
        }
        self.push(session, observation, mark);
    }

    /// Queues the prompts of `history` past the last one sent, reading by
    /// reference and copying only those.
    fn prompts(history: Option<&SharedHistory>, mark: &Mark) -> (Vec<Prompt>, Option<CaudraId>) {
        let Some(history) = history else {
            return (Vec::new(), None);
        };
        let snapshot = history.load();
        if Epoch(snapshot.rewrite_generation) != mark.epoch {
            return (Vec::new(), None);
        }
        opening_prompts(&snapshot.messages, mark.sent)
    }

    fn observe_prompts(&self, session: CaudraId, history: Option<&SharedHistory>, observed: Mark) {
        let (prompts, newest) = Self::prompts(history, &observed);
        let mut marks = self.shared.marks();
        let mark = marks.entry(session).or_default();
        if mark.load != observed.load || mark.epoch != observed.epoch {
            return;
        }
        mark.sent = newest.or(mark.sent);
        for prompt in prompts {
            self.push(session, Observation::Prompt(prompt), mark);
        }
    }

    /// The terminal handed `session`'s `items` to storage.
    pub fn saved(&self, session: CaudraId, items: &[HistoryItem]) {
        let saved = Box::new(Saved::of(items));
        let mut marks = self.shared.marks();
        let mark = marks.entry(session).or_default();
        self.push(session, Observation::Saved(saved), mark);
    }

    /// Queues `observation`, in the session's epoch now, while the queue
    /// holds less than its share of events and of bytes, and otherwise drops
    /// it, as a gap.
    fn push(&self, session: CaudraId, observation: Observation, mark: &Mark) {
        let bytes = observation.bytes();
        let queued = &self.shared.queued_bytes;
        let taken = queued.fetch_add(bytes, Ordering::AcqRel) + bytes <= QUEUED_BYTES
            && self
                .queue
                .try_send(Queued::Observed(
                    session,
                    mark.epoch,
                    mark.load,
                    observation,
                ))
                .is_ok();
        if !taken {
            queued.fetch_sub(bytes, Ordering::AcqRel);
            self.shared.dropped.store(true, Ordering::Release);
        }
    }
}

impl Drop for FollowClient {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        let _ = self.queue.try_send(Queued::Wake);
    }
}

struct Worker {
    record: PathBuf,
    timing: FollowTiming,
    queued: Receiver<Queued>,
    shared: Arc<Shared>,
    holdings: Holdings,
    held: Vec<CaudraId>,
    /// When `holdings` was last asked.
    looked: Option<Instant>,
    in_flight: HashMap<CaudraId, Kept>,
    announced: HashMap<CaudraId, u64>,
}

impl Worker {
    fn run(mut self) {
        let mut backoff = self.timing.reconnect_first;
        while !self.closed() {
            self.look();
            let held = self.held.clone();
            if held.is_empty() {
                self.idle(self.timing.discovery);
                continue;
            }
            let target = match connect::discover(&self.record) {
                Ok(Some(target)) => target,
                Ok(None) => {
                    self.idle(self.timing.discovery);
                    continue;
                }
                Err(error) => {
                    tracing::debug!(%error, "no server to follow sessions from");
                    self.idle(self.timing.discovery);
                    continue;
                }
            };
            let hello = TerminalFrame::Hello {
                version: FOLLOW_PROTOCOL_VERSION,
                pid: process::id(),
                sessions: held.clone(),
            };
            match connect::open(&target, &hello, self.timing.handshake) {
                Ok((stream, welcome)) => {
                    backoff = self.timing.reconnect_first;
                    if let Err(error) = self.stream(stream, welcome, held) {
                        tracing::debug!(%error, server = target.pid, "follow connection ended");
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, server = target.pid, "server refused to follow");
                }
            }
            self.idle(backoff);
            backoff = (backoff * 2).min(self.timing.reconnect_max);
        }
    }

    /// Waits `wait`, keeping only where each session's turn stands of what
    /// the event loop hands over meanwhile.
    fn idle(&mut self, wait: Duration) {
        let deadline = Instant::now() + wait;
        while !self.closed() {
            match self.queued.recv_deadline(deadline) {
                Ok(Queued::Observed(session, epoch, load, observation)) => {
                    self.take(session, epoch, load, observation);
                }
                Ok(Queued::Wake) => {}
                Err(_) => return,
            }
        }
    }

    /// Takes `observation` of `session`, observed in `epoch`, off the queue
    /// into the turn kept in flight, and returns the event it is. What shows
    /// something but was observed before the session's epoch now goes, as a
    /// gap storage fills in.
    fn take(
        &mut self,
        session: CaudraId,
        epoch: Epoch,
        load: u64,
        observation: Observation,
    ) -> Option<StreamEvent> {
        self.shared
            .queued_bytes
            .fetch_sub(observation.bytes(), Ordering::AcqRel);
        let (current, loaded, in_flight) = self.turn(session);
        if loaded != load {
            return None;
        }
        if epoch < current && observation.shows() {
            self.shared.dropped.store(true, Ordering::Release);
            return None;
        }
        if let Observation::Saved(saved) = &observation {
            in_flight.stored(
                |message| saved.messages.contains(&message),
                |call| saved.results.contains(call),
            );
        }
        let event = named(in_flight, observation)?;
        in_flight.apply(&event);
        Some(event)
    }

    /// The turn of `session` kept in flight, in the session's epoch now: a
    /// newer one than it was kept in drops its prompts.
    fn turn(&mut self, session: CaudraId) -> (Epoch, u64, &mut InFlight) {
        let (current, load) = {
            let mut marks = self.shared.marks();
            let mark = marks.entry(session).or_default();
            (mark.epoch, mark.load)
        };
        let kept = self.in_flight.entry(session).or_default();
        if kept.load != load {
            *kept = Kept {
                epoch: current,
                load,
                in_flight: InFlight::default(),
            };
        } else if kept.epoch < current {
            kept.epoch = current;
            kept.in_flight.rewritten();
        }
        (current, kept.load, &mut kept.in_flight)
    }

    /// Writes `event` of `session` in pieces that each fit a frame, each
    /// within the time one frame may take; one that still does not fit goes
    /// as a gap, which storage fills in, rather than ending the connection.
    fn send(
        &mut self,
        stream: &mut Stream,
        session: CaudraId,
        epoch: Epoch,
        incarnation: u64,
        event: StreamEvent,
    ) -> Result<(), FrameError> {
        self.announce(stream, session)?;
        for event in event.pieces() {
            let frame = match encode_frame(&TerminalFrame::Event {
                session,
                incarnation,
                epoch,
                event,
            }) {
                Err(FrameError::TooLong(length)) => {
                    tracing::debug!(length, %session, "a followed event too long for a frame");
                    encode_frame(&TerminalFrame::Event {
                        session,
                        incarnation,
                        epoch,
                        event: StreamEvent::Gap,
                    })?
                }
                frame => frame?,
            };
            Within::new(stream, self.timing.write_timeout).write_all(&frame)?;
        }
        Ok(())
    }

    fn announce(&mut self, stream: &mut Stream, session: CaudraId) -> Result<(), FrameError> {
        let incarnation = self.shared.marks().entry(session).or_default().load;
        if self.announced.get(&session) != Some(&incarnation) {
            let frame = encode_frame(&TerminalFrame::Begin {
                session,
                incarnation,
            })?;
            Within::new(stream, self.timing.write_timeout).write_all(&frame)?;
            self.announced.insert(session, incarnation);
        }
        Ok(())
    }

    fn stream(
        &mut self,
        mut stream: Stream,
        welcome: ServerFrame,
        mut sent: Vec<CaudraId>,
    ) -> Result<(), FrameError> {
        let ServerFrame::Welcome { followed, .. } = welcome else {
            return Ok(());
        };
        let (answer, answers) = flume::bounded(ANSWERS);
        let mut reader = stream.try_clone()?;
        thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || read_answers(&mut reader, &answer))?;
        self.in_flight.retain(|session, _| sent.contains(session));
        self.forget_shown();
        self.shared.dropped.store(false, Ordering::Release);
        self.shared.streaming.store(true, Ordering::Release);
        let streamed = self.streamed(&mut stream, &answers, followed, &mut sent);
        self.shared.streaming.store(false, Ordering::Release);
        let _ = stream.shutdown(Shutdown::Both);
        streamed
    }

    fn streamed(
        &mut self,
        stream: &mut Stream,
        answers: &Receiver<Answer>,
        welcomed: Vec<CaudraId>,
        sent: &mut Vec<CaudraId>,
    ) -> Result<(), FrameError> {
        let mut followed = HashSet::new();
        self.announced.clear();
        for &session in sent.iter() {
            self.announce(stream, session)?;
        }
        self.follow(stream, welcomed, &mut followed)?;
        enum Woke {
            Queued(Queued),
            Answer(Answer),
            Idle,
        }
        while !self.closed() {
            let woke = Selector::new()
                .recv(&self.queued, |queued| {
                    queued.map_or(Woke::Idle, Woke::Queued)
                })
                .recv(answers, |answer| {
                    Woke::Answer(answer.unwrap_or(Answer::Closed))
                })
                .wait_timeout(self.timing.discovery)
                .unwrap_or(Woke::Idle);
            match woke {
                Woke::Queued(Queued::Observed(session, epoch, load, observation)) => {
                    if let Some(event) = self.take(session, epoch, load, observation)
                        && followed.contains(&session)
                    {
                        self.send(stream, session, epoch, load, event)?;
                    }
                }
                Woke::Answer(Answer::Followed(sessions)) => {
                    for &session in &sessions {
                        self.announced.remove(&session);
                        self.announce(stream, session)?;
                    }
                    self.follow(stream, sessions, &mut followed)?;
                }
                Woke::Answer(Answer::Closed) => return Ok(()),
                Woke::Queued(Queued::Wake) | Woke::Idle => {}
            }
            if self.shared.dropped.swap(false, Ordering::AcqRel) {
                for &session in &followed {
                    let (epoch, load, _) = self.turn(session);
                    self.send(stream, session, epoch, load, StreamEvent::Gap)?;
                }
            }
            self.look();
            if self.held != *sent {
                let held = &self.held;
                self.in_flight.retain(|session, _| held.contains(session));
                let hold = encode_frame(&TerminalFrame::Hold {
                    sessions: held.clone(),
                })?;
                Within::new(stream, self.timing.write_timeout).write_all(&hold)?;
                sent.clone_from(held);
            }
            for &session in sent.iter() {
                self.announce(stream, session)?;
            }
        }
        Ok(())
    }

    /// Streams `sessions` from now on, first telling what each one a server
    /// did not follow yet showed so far of its running turn.
    fn follow(
        &mut self,
        stream: &mut Stream,
        sessions: Vec<CaudraId>,
        followed: &mut HashSet<CaudraId>,
    ) -> Result<(), FrameError> {
        for &session in &sessions {
            if followed.contains(&session) || !self.in_flight.contains_key(&session) {
                continue;
            }
            let (epoch, load, in_flight) = self.turn(session);
            for event in in_flight.replay() {
                self.send(stream, session, epoch, load, event)?;
            }
        }
        *followed = sessions.into_iter().collect();
        Ok(())
    }

    /// Keeps only where each session's turn stands, as a connection opens:
    /// what it showed while no server took its events went unobserved.
    fn forget_shown(&mut self) {
        self.in_flight = self
            .in_flight
            .drain()
            .map(|(session, kept)| {
                let in_flight = kept.in_flight.running();
                (session, Kept { in_flight, ..kept })
            })
            .collect();
    }

    /// Asks which sessions are held, at most once each discovery interval.
    fn look(&mut self) {
        if self
            .looked
            .is_none_or(|looked| looked.elapsed() >= self.timing.discovery)
        {
            self.held = (self.holdings)();
            self.held.truncate(MAX_HELD_SESSIONS);
            self.looked = Some(Instant::now());
        }
    }

    fn closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }
}

/// The event `observation` is, under the message streaming now; a delta
/// before any message started names none, and is left to storage.
fn named(in_flight: &InFlight, observation: Observation) -> Option<StreamEvent> {
    Some(match observation {
        Observation::Prompt(Prompt { message, text }) => StreamEvent::Prompt { message, text },
        Observation::Message(message) => StreamEvent::MessageStarted { message },
        Observation::Text(text) => StreamEvent::Text {
            message: in_flight.message()?,
            text,
        },
        Observation::Thinking(text) => StreamEvent::Thinking {
            message: in_flight.message()?,
            text,
        },
        Observation::ToolStarted { id, name } => StreamEvent::ToolStarted { id, name },
        Observation::ToolOutput { id, output } => StreamEvent::ToolOutput { id, output },
        Observation::ToolEnded { id, failed } => StreamEvent::ToolEnded { id, failed },
        Observation::TurnEnded { cancelled, error } => StreamEvent::TurnEnded { cancelled, error },
        Observation::Saved(saved) => StreamEvent::Saved { items: saved.items },
    })
}

/// Takes the server's answers: only a list of what a browser follows may
/// come after the welcome, and anything else ends the connection.
fn read_answers(reader: &mut Stream, answers: &Sender<Answer>) {
    loop {
        let answer = match read_frame::<ServerFrame>(reader) {
            Ok(ServerFrame::Followed { sessions, .. }) => Answer::Followed(sessions),
            Ok(unexpected) => {
                tracing::debug!(?unexpected, "the server sent a follow frame out of turn");
                Answer::Closed
            }
            Err(_) => Answer::Closed,
        };
        let closed = matches!(answer, Answer::Closed);
        if answers.send(answer).is_err() || closed {
            let _ = reader.shutdown(Shutdown::Both);
            return;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::sync::mpsc;

    use caudra_providers::{ContentBlock, ImageMediaType, ImageSource, Message, Role};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::agent::History;
    use crate::follow::{
        FollowEvent, FollowHub, HELLO_FIRST, IMAGE_PLACEHOLDER, read_frame, write_frame,
    };
    use crate::tools::ToolEffect;
    use crate::{ToolDoneEvent, ToolStartEvent};

    const SECRET: &str = "follow-secret";
    const RECORD_MODE: u32 = 0o600;
    const SOCKET: &str = "serve.sock";
    const RESTARTED_SOCKET: &str = "restarted.sock";
    const RECORD: &str = "serve.json";
    const HEAD_END: &[u8] = b"\r\n\r\n";
    const SWITCHED: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\n\r\n";
    /// Short waits between attempts, and a write that waits on the server
    /// for as long as any test runs, so only the queue can drop.
    const QUICK: FollowTiming = FollowTiming {
        discovery: Duration::from_millis(5),
        reconnect_first: Duration::from_millis(1),
        reconnect_max: Duration::from_millis(5),
        write_timeout: Duration::from_secs(600),
        handshake: Duration::from_secs(600),
    };
    /// Far more than the queue and the socket's buffer hold together.
    const OBSERVED_EVENTS: usize = 50_000;
    const DELTA_BYTES: usize = 1024;
    /// What observing every event may take at most on a loaded machine; a
    /// blocked event loop never finishes.
    const OBSERVE_BOUND: Duration = Duration::from_secs(20);
    const WAIT: Duration = Duration::from_secs(60);
    const NEVER_BLOCKED: &str = "observing must never wait on a server that does not read";
    const NO_STREAM: &str = "the client never streamed to the server, or never stopped";
    const AFTER_RESTART: &str = "after the restart";
    const RUNNING_CALL: &str = "call-still-running";
    const ENDED_CALL: &str = "call-ended-while-no-server-ran";
    const TOOL_NAME: &str = "shell";
    const AFTER: &str = "said after";
    /// Far more than a frame takes.
    const LONG_TEXT_BYTES: usize = 300 * 1024;
    /// What JSON writes as six bytes each.
    const CONTROL: &str = "\u{1}";
    /// What a slow server waits between the bytes it answers with.
    const TRICKLE: Duration = Duration::from_millis(10);
    /// Far fewer bytes than the head a client takes at most, which a client
    /// that only times each read waits for.
    const TRICKLED_AT_MOST: usize = 1024;
    const SLOW_HANDSHAKE: FollowTiming = FollowTiming {
        handshake: Duration::from_millis(200),
        ..QUICK
    };
    const SWITCHING: &[u8] = b"HTTP/1.1 101 ";
    /// Far more than the queue's bytes, in deltas as long as one may be.
    const FLOODED_DELTAS: usize = 1024;
    const PROMPT_TEXT: &str = "rename foo to bar";
    const STEER_TEXT: &str = "and keep the old name as an alias";
    const QUEUED_TEXT: &str = "then run the tests";
    const IMAGE_DATA: &str = "b64data";
    const CANCEL_MARKER: &str = "[Cancelled by user]";
    const ANCHOR: &str = "[compacted]";
    /// The messages a compaction sums up: a turn before the one under way.
    const SUMMARIZED: usize = 2;
    /// Deltas as long as one may be, far more than a socket's buffer and
    /// half what the queue's bytes hold, so the writer stops on a server
    /// that does not read with them still queued.
    const BLOCKING_DELTAS: usize = 64;
    /// The generation a compaction or a revert carries a fresh session to.
    const COMPACTED: Epoch = Epoch(1);
    const REVERTED: Epoch = Epoch(1);
    const MODEL: &str = "openai/gpt-6.1-terra";
    const THINKING: &str = "high";

    /// Writes the serve record naming `socket`, as `caudra serve` does.
    fn record(dir: &Path, socket: &Path) -> PathBuf {
        let path = dir.join(RECORD);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(RECORD_MODE)
            .open(&path)
            .unwrap();
        let record = json!({ "pid": process::id(), "socket": socket, "secret": SECRET });
        file.write_all(record.to_string().as_bytes()).unwrap();
        path
    }

    /// Takes one follow connection on `listener`: answers its upgrade and
    /// welcomes its hello, following every session it names.
    fn welcome(listener: &UnixListener) -> (UnixStream, Vec<CaudraId>) {
        welcome_following(listener, true)
    }

    /// Reads the request head a follow connection opens with.
    fn accept(listener: &UnixListener) -> UnixStream {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(HEAD_END) {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        stream
    }

    fn welcome_following(listener: &UnixListener, follows: bool) -> (UnixStream, Vec<CaudraId>) {
        let mut stream = accept(listener);
        stream.write_all(SWITCHED).unwrap();
        let TerminalFrame::Hello { sessions, .. } = read_frame(&mut stream).unwrap() else {
            panic!("{HELLO_FIRST}");
        };
        let welcome = ServerFrame::Welcome {
            followed: if follows {
                sessions.clone()
            } else {
                Vec::new()
            },
            refused: Vec::new(),
        };
        write_frame(&mut stream, &welcome).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        (stream, sessions)
    }

    /// The text `server` is streamed of `session` until it took `bytes` of
    /// it, every frame on the way an event of that session.
    fn next_event(server: &mut UnixStream) -> Result<TerminalFrame, FrameError> {
        loop {
            let frame = read_frame(server)?;
            if !matches!(frame, TerminalFrame::Begin { .. }) {
                return Ok(frame);
            }
        }
    }

    fn streamed_text(server: &mut UnixStream, session: CaudraId, bytes: usize) -> String {
        let mut text = String::new();
        while text.len() < bytes {
            match next_event(server).unwrap() {
                TerminalFrame::Event {
                    session: of,
                    incarnation: 0,
                    epoch: _,
                    event: StreamEvent::Text { text: piece, .. },
                } if of == session => text.push_str(&piece),
                TerminalFrame::Event { session: of, .. } if of == session => {}
                other => panic!("only events of the session stream: {other:?}"),
            }
        }
        text
    }

    fn until_streaming(client: &FollowClient, streaming: bool) {
        let deadline = Instant::now() + WAIT;
        while client.streaming() != streaming {
            assert!(Instant::now() < deadline, "{NO_STREAM}");
            thread::yield_now();
        }
    }

    fn tool_start(id: &str) -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: id.into(),
            effect: ToolEffect::Unknown,
            tool: Arc::from(TOOL_NAME),
            summary: String::new(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
        }))
    }

    fn tool_done(id: &str) -> AgentEvent {
        AgentEvent::ToolDone(Box::new(ToolDoneEvent::error(id.into(), String::new())))
    }

    fn tool_started(session: CaudraId, id: &str) -> TerminalFrame {
        TerminalFrame::Event {
            session,
            incarnation: 0,
            epoch: Epoch::default(),
            event: StreamEvent::ToolStarted {
                id: id.to_owned(),
                name: TOOL_NAME.to_owned(),
            },
        }
    }

    fn following(dir: &TempDir, socket: &Path, session: CaudraId) -> Arc<FollowClient> {
        following_within(dir, socket, session, QUICK)
    }

    fn following_within(
        dir: &TempDir,
        socket: &Path,
        session: CaudraId,
        timing: FollowTiming,
    ) -> Arc<FollowClient> {
        let record = record(dir.path(), socket);
        Arc::new(FollowClient::start_with(
            record,
            timing,
            Box::new(move || vec![session]),
        ))
    }

    fn delta(text: &str) -> AgentEvent {
        AgentEvent::TextDelta {
            text: text.to_owned(),
        }
    }

    fn message_started(id: CaudraId) -> AgentEvent {
        AgentEvent::MessageStarted {
            id,
            model: MODEL.to_owned(),
            thinking: Some(THINKING.to_owned()),
        }
    }

    #[test]
    fn model_settings_leave_the_followed_message_and_text_intact() {
        let (queue, queued) = flume::bounded(QUEUED_EVENTS);
        let client = FollowClient {
            queue,
            shared: Arc::new(Shared::default()),
        };
        client.shared.streaming.store(true, Ordering::Release);
        let session = CaudraId::generate();
        let message = CaudraId::generate();
        for event in [
            message_started(message),
            AgentEvent::SettingsChanged {
                model: MODEL.to_owned(),
                thinking: Some(THINKING.to_owned()),
            },
            delta(AFTER),
        ] {
            client.observe(session, &event, None, Epoch::default());
        }
        assert!(matches!(
            queued.try_recv().unwrap(),
            Queued::Observed(_, _, _, Observation::Message(id)) if id == message
        ));
        assert!(matches!(
            queued.try_recv().unwrap(),
            Queued::Observed(_, _, _, Observation::Text(text)) if text == AFTER
        ));
        assert!(queued.is_empty());
    }

    fn compaction_done() -> AgentEvent {
        AgentEvent::CompactionDone {
            rewrite_generation: COMPACTED.0,
        }
    }

    #[test_case::test_case(Epoch(0); "lost_generation")]
    #[test_case::test_case(Epoch(2); "same_generation")]
    fn reopening_a_session_reseeds_and_forgets_its_previous_observations(seed: Epoch) {
        const BEFORE: Epoch = Epoch(2);
        let (queue, queued) = flume::bounded(QUEUED_EVENTS);
        let shared = Arc::new(Shared::default());
        let client = FollowClient {
            queue,
            shared: Arc::clone(&shared),
        };
        let mut worker = Worker {
            record: PathBuf::new(),
            timing: QUICK,
            queued,
            shared,
            holdings: Box::new(Vec::new),
            held: Vec::new(),
            looked: None,
            in_flight: HashMap::new(),
            announced: HashMap::new(),
        };
        let session = CaudraId::generate();
        let message = CaudraId::generate();
        let (_, mirror) = history_of(vec![(Message::user(PROMPT_TEXT.into()), message)]);
        client.began(session, BEFORE);
        client.observe(session, &tool_start(RUNNING_CALL), None, BEFORE);
        worker.idle(Duration::ZERO);
        client.observe(session, &tool_start(ENDED_CALL), None, BEFORE);
        client.began(session, seed);
        assert_eq!(client.shared.epoch(session), seed);
        worker.idle(Duration::ZERO);
        assert!(worker.turn(session).2.replay().is_empty());
        client.began(session, Epoch::default());
        client.observe(
            session,
            &message_started(message),
            Some(&mirror),
            Epoch::default(),
        );
        worker.idle(Duration::ZERO);
        client.began(session, Epoch::default());
        client.observe(
            session,
            &message_started(message),
            Some(&mirror),
            Epoch::default(),
        );
        worker.idle(Duration::ZERO);
        assert_eq!(
            worker.turn(session).2.replay(),
            vec![
                StreamEvent::Prompt {
                    message,
                    text: PROMPT_TEXT.into()
                },
                StreamEvent::MessageStarted { message },
            ]
        );
        assert_eq!(client.shared.queued_bytes.load(Ordering::Acquire), 0);
    }

    #[test_case::test_case(false, 0; "taken_delta_after_rollback")]
    #[test_case::test_case(false, 2; "taken_delta_at_same_generation")]
    #[test_case::test_case(true, 0; "reconnect_replay_after_rollback")]
    #[test_case::test_case(true, 2; "reconnect_replay_at_same_generation")]
    fn a_taken_frame_keeps_its_load_across_a_reopen(replay: bool, seed: u64) {
        const BEFORE: Epoch = Epoch(2);
        let (queue, queued) = flume::bounded(QUEUED_EVENTS);
        let shared = Arc::new(Shared::default());
        let client = FollowClient {
            queue,
            shared: Arc::clone(&shared),
        };
        let mut worker = Worker {
            record: PathBuf::new(),
            timing: QUICK,
            queued,
            shared,
            holdings: Box::new(Vec::new),
            held: Vec::new(),
            looked: None,
            in_flight: HashMap::new(),
            announced: HashMap::new(),
        };
        let session = CaudraId::generate();
        let message = CaudraId::generate();
        client.began(session, BEFORE);
        client.observe(session, &message_started(message), None, BEFORE);
        let (epoch, load, event) = loop {
            if let Queued::Observed(id, epoch, load, observation) = worker.queued.recv().unwrap() {
                break (
                    epoch,
                    load,
                    worker.take(id, epoch, load, observation).unwrap(),
                );
            }
        };
        let mut events = if replay {
            worker.turn(session).2.replay()
        } else {
            vec![event]
        };
        events.extend([StreamEvent::Saved { items: 1 }, StreamEvent::Gap]);
        let count = events.len();
        let hub = FollowHub::new();
        let link = hub.attach(process::id()).unwrap();
        link.hold(&[session], &[]);
        link.begin(session, load);
        let subscription = hub.follow(session).unwrap();
        link.publish(
            session,
            load,
            epoch,
            StreamEvent::MessageStarted { message },
        );
        let queued_before = subscription.events().recv_timeout(WAIT).unwrap();
        let replacement = CaudraId::generate();
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        let (ready, taken) = mpsc::channel();
        let (resume, resumed) = mpsc::channel();
        let sending = thread::spawn(move || {
            ready.send(()).unwrap();
            resumed.recv_timeout(WAIT).unwrap();
            for event in events {
                worker
                    .send(&mut writer, session, epoch, load, event)
                    .unwrap();
            }
            let (epoch, load, _) = worker.turn(session);
            worker
                .send(
                    &mut writer,
                    session,
                    epoch,
                    load,
                    StreamEvent::MessageStarted {
                        message: replacement,
                    },
                )
                .unwrap();
        });
        taken.recv_timeout(WAIT).unwrap();
        client.began(session, Epoch(seed));
        resume.send(()).unwrap();
        let replacement_load = client.shared.marks()[&session].load;
        assert_ne!(load, replacement_load);
        for _ in 0..count + 2 {
            match read_frame(&mut reader).unwrap() {
                TerminalFrame::Begin {
                    session,
                    incarnation,
                } => {
                    assert_eq!(incarnation, replacement_load);
                    link.begin(session, incarnation);
                }
                TerminalFrame::Event {
                    session,
                    incarnation,
                    epoch,
                    event,
                } => {
                    let expected = if event
                        == (StreamEvent::MessageStarted {
                            message: replacement,
                        }) {
                        replacement_load
                    } else {
                        load
                    };
                    assert_eq!(incarnation, expected);
                    link.publish(session, incarnation, epoch, event);
                }
                other => panic!("unexpected frame: {other:?}"),
            }
        }
        sending.join().unwrap();
        assert!(subscription.take_revoked());
        assert!(subscription.current(queued_before).is_none());
        let shown: Vec<_> = subscription
            .events()
            .drain()
            .filter_map(|told| subscription.current(told))
            .filter(|event| matches!(event, FollowEvent::Stream(..)))
            .collect();
        assert_eq!(
            shown,
            vec![FollowEvent::Stream(
                Epoch(seed),
                StreamEvent::MessageStarted {
                    message: replacement
                }
            )]
        );
    }

    #[test]
    fn a_server_that_never_reads_never_holds_up_the_event_loop_and_hears_of_the_gap() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, held) = welcome(&listener);
        until_streaming(&client, true);

        let (observed, done) = mpsc::channel();
        let observer = Arc::clone(&client);
        thread::spawn(move || {
            let began = Instant::now();
            let message = message_started(CaudraId::generate());
            observer.observe(session, &message, None, Epoch::default());
            let delta = AgentEvent::TextDelta {
                text: "x".repeat(DELTA_BYTES),
            };
            for _ in 0..OBSERVED_EVENTS {
                observer.observe(session, &delta, None, Epoch::default());
            }
            let _ = observed.send(began.elapsed());
        });
        let observing = done.recv_timeout(OBSERVE_BOUND).expect(NEVER_BLOCKED);
        let gap = loop {
            if let TerminalFrame::Event {
                session,
                event: StreamEvent::Gap,
                ..
            } = next_event(&mut server).unwrap()
            {
                break session;
            }
        };

        assert_eq!(held, [session]);
        assert!(observing < OBSERVE_BOUND, "{NEVER_BLOCKED}: {observing:?}");
        assert_eq!(gap, session);
    }

    /// R2-W5, R5-Y2: a server that restarts mid-turn is streamed to again:
    /// the message that started while none ran names what follows it, and of
    /// the calls, only those still running are told again, though none of
    /// their ends was streamed, each in the order it came.
    #[test]
    fn a_server_that_restarts_mid_turn_is_told_the_calls_still_running() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut first, _) = welcome(&listener);
        until_streaming(&client, true);
        let before = CaudraId::generate();
        client.observe(session, &message_started(before), None, Epoch::default());
        client.observe(session, &tool_start(RUNNING_CALL), None, Epoch::default());
        client.observe(session, &tool_start(ENDED_CALL), None, Epoch::default());
        let streamed_before: Vec<TerminalFrame> =
            (0..3).map(|_| next_event(&mut first).unwrap()).collect();
        assert_eq!(
            streamed_before,
            [
                TerminalFrame::Event {
                    session,
                    incarnation: 0,
                    epoch: Epoch::default(),
                    event: StreamEvent::MessageStarted { message: before },
                },
                tool_started(session, RUNNING_CALL),
                tool_started(session, ENDED_CALL),
            ]
        );

        drop((first, listener));
        fs::remove_file(&socket).unwrap();
        until_streaming(&client, false);
        let message = CaudraId::generate();
        client.observe(session, &tool_done(ENDED_CALL), None, Epoch::default());
        client.observe(session, &message_started(message), None, Epoch::default());
        let restarted = dir.path().join(RESTARTED_SOCKET);
        let listener = UnixListener::bind(&restarted).unwrap();
        record(dir.path(), &restarted);
        let (mut second, held) = welcome(&listener);
        until_streaming(&client, true);
        client.observe(session, &delta(AFTER_RESTART), None, Epoch::default());

        assert_eq!(held, [session]);
        let streamed: Vec<TerminalFrame> =
            (0..3).map(|_| next_event(&mut second).unwrap()).collect();
        assert_eq!(
            streamed,
            [
                tool_started(session, RUNNING_CALL),
                TerminalFrame::Event {
                    session,
                    incarnation: 0,
                    epoch: Epoch::default(),
                    event: StreamEvent::MessageStarted { message },
                },
                TerminalFrame::Event {
                    session,
                    incarnation: 0,
                    epoch: Epoch::default(),
                    event: StreamEvent::Text {
                        message,
                        text: AFTER_RESTART.to_owned(),
                    },
                },
            ]
        );
    }

    /// A history of `messages`, and the mirror the event loop reads it by.
    fn history_of(messages: Vec<(Message, CaudraId)>) -> (History, SharedHistory) {
        let mirror = SharedHistory::default();
        let mut history = History::new(Vec::new()).with_mirror(Arc::clone(&mirror));
        for (message, group) in messages {
            history.push_in(message, group);
        }
        (history, mirror)
    }

    fn calling(call: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(call, TOOL_NAME, json!({}))],
            ..Message::default()
        }
    }

    /// R3-V1, R4-X1: the prompts a turn answers stream ahead of the turn's
    /// first message, each once, and a prompt given mid-turn ahead of the
    /// message that answers it, without the ones sent before.
    #[test]
    fn a_turn_streams_its_prompts_ahead_of_it_once() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome(&listener);
        until_streaming(&client, true);
        let (opening, queued, steered) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );
        let (first, second) = (CaudraId::generate(), CaudraId::generate());
        let (mut history, mirror) = history_of(vec![
            (Message::user(PROMPT_TEXT.into()), opening),
            (Message::user(QUEUED_TEXT.into()), queued),
        ]);

        let started = message_started;
        client.observe(session, &started(first), Some(&mirror), Epoch::default());
        client.observe(
            session,
            &tool_start(RUNNING_CALL),
            Some(&mirror),
            Epoch::default(),
        );
        history.push_in(calling(RUNNING_CALL), first);
        history.push_in(Message::user(STEER_TEXT.into()), steered);
        client.observe(session, &started(second), Some(&mirror), Epoch::default());

        let event = |event| TerminalFrame::Event {
            session,
            incarnation: 0,
            epoch: Epoch::default(),
            event,
        };
        let prompt = |message, text: &str| {
            event(StreamEvent::Prompt {
                message,
                text: text.to_owned(),
            })
        };
        let streamed: Vec<TerminalFrame> =
            (0..6).map(|_| next_event(&mut server).unwrap()).collect();
        assert_eq!(
            streamed,
            [
                prompt(opening, PROMPT_TEXT),
                prompt(queued, QUEUED_TEXT),
                event(StreamEvent::MessageStarted { message: first }),
                tool_started(session, RUNNING_CALL),
                prompt(steered, STEER_TEXT),
                event(StreamEvent::MessageStarted { message: second }),
            ]
        );
    }

    /// R4-X1: a turn that follows one a marker ended streams only its own
    /// prompt, not the one sent before the marker.
    #[test]
    fn a_turn_after_a_cancelled_one_streams_only_its_own_prompt() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome(&listener);
        until_streaming(&client, true);
        let (cancelled, next) = (CaudraId::generate(), CaudraId::generate());
        let (first, second) = (CaudraId::generate(), CaudraId::generate());
        let (mut history, mirror) =
            history_of(vec![(Message::user(PROMPT_TEXT.into()), cancelled)]);

        let started = message_started;
        client.observe(session, &started(first), Some(&mirror), Epoch::default());
        history.push_in(
            Message::synthetic(CANCEL_MARKER.into()),
            CaudraId::generate(),
        );
        history.push_in(Message::user(QUEUED_TEXT.into()), next);
        client.observe(session, &started(second), Some(&mirror), Epoch::default());

        let event = |event| TerminalFrame::Event {
            session,
            incarnation: 0,
            epoch: Epoch::default(),
            event,
        };
        let streamed: Vec<TerminalFrame> =
            (0..4).map(|_| next_event(&mut server).unwrap()).collect();
        assert_eq!(
            streamed,
            [
                event(StreamEvent::Prompt {
                    message: cancelled,
                    text: PROMPT_TEXT.to_owned(),
                }),
                event(StreamEvent::MessageStarted { message: first }),
                event(StreamEvent::Prompt {
                    message: next,
                    text: QUEUED_TEXT.to_owned(),
                }),
                event(StreamEvent::MessageStarted { message: second }),
            ]
        );
    }

    /// R4-X1: a prompt of an image alone, whose turn calls a tool first,
    /// streams ahead of the call as the placeholder a stored one shows.
    #[test]
    fn an_image_prompt_streams_ahead_of_the_call_it_led_to() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome(&listener);
        until_streaming(&client, true);
        let (prompt, call) = (CaudraId::generate(), CaudraId::generate());
        let image = ImageSource {
            media_type: ImageMediaType::Png,
            data: Arc::from(IMAGE_DATA),
        };
        let (_history, mirror) = history_of(vec![
            (
                Message::user_with_images(String::new(), vec![image]),
                prompt,
            ),
            (calling(RUNNING_CALL), call),
        ]);

        client.observe(
            session,
            &tool_start(RUNNING_CALL),
            Some(&mirror),
            Epoch::default(),
        );

        let streamed: Vec<TerminalFrame> =
            (0..2).map(|_| next_event(&mut server).unwrap()).collect();
        assert_eq!(
            streamed,
            [
                TerminalFrame::Event {
                    session,
                    incarnation: 0,
                    epoch: Epoch::default(),
                    event: StreamEvent::Prompt {
                        message: prompt,
                        text: IMAGE_PLACEHOLDER.to_owned(),
                    },
                },
                tool_started(session, RUNNING_CALL),
            ]
        );
    }

    fn until_drained(client: &FollowClient) {
        let deadline = Instant::now() + WAIT;
        while !client.queue.is_empty() {
            assert!(Instant::now() < deadline, "{NO_STREAM}");
            thread::yield_now();
        }
    }

    /// The first `count` events `server` is streamed of `session` once it
    /// starts following it, after the writer took all `client` observed.
    fn followed_late(
        client: &FollowClient,
        server: &mut UnixStream,
        session: CaudraId,
        count: usize,
    ) -> Vec<StreamEvent> {
        followed_late_in(client, server, session, count)
            .into_iter()
            .map(|(_, event)| event)
            .collect()
    }

    /// As [`followed_late`], each event with the epoch it carries.
    fn followed_late_in(
        client: &FollowClient,
        server: &mut UnixStream,
        session: CaudraId,
        count: usize,
    ) -> Vec<(Epoch, StreamEvent)> {
        until_drained(client);
        let followed = ServerFrame::Followed {
            sessions: vec![session],
            refused: Vec::new(),
        };
        write_frame(server, &followed).unwrap();
        (0..count)
            .map(|_| match next_event(server).unwrap() {
                TerminalFrame::Event {
                    session: of,
                    epoch,
                    event,
                    ..
                } if of == session => (epoch, event),
                other => panic!("only events of the session stream: {other:?}"),
            })
            .collect()
    }

    /// The events `server` is streamed of `session`, gaps left out, up to
    /// and with the first that `last` matches.
    fn streamed_until(
        server: &mut UnixStream,
        session: CaudraId,
        last: impl Fn(&StreamEvent) -> bool,
    ) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        loop {
            match next_event(server).unwrap() {
                TerminalFrame::Event {
                    event: StreamEvent::Gap,
                    ..
                } => {}
                TerminalFrame::Event {
                    session: of, event, ..
                } if of == session => {
                    let done = last(&event);
                    events.push(event);
                    if done {
                        return events;
                    }
                }
                other => panic!("only events of the session stream: {other:?}"),
            }
        }
    }

    /// Compacts `history` as a compaction does: an anchor in place of the
    /// turns it sums up, and copies of the rest under new ids.
    fn compact(history: &mut History) {
        let superseded = history.item_at_message_boundary(SUMMARIZED);
        let tail = history.as_slice()[SUMMARIZED..].to_vec();
        history.replace_superseding(
            [vec![Message::synthetic(ANCHOR.into())], tail].concat(),
            superseded,
        );
    }

    /// R6-Z1: a rewrite the queue has no room left to say still fences what
    /// was observed before it: a prompt queued under its old id never comes
    /// back, and a reconnect tells the turn without it.
    #[test]
    fn a_rewrite_past_a_full_queue_fences_what_was_observed_before_it() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (first_server, _) = welcome(&listener);
        until_streaming(&client, true);
        let (first, second) = (CaudraId::generate(), CaudraId::generate());
        let (mut history, mirror) = history_of(vec![
            (Message::user(QUEUED_TEXT.into()), CaudraId::generate()),
            (calling(ENDED_CALL), CaudraId::generate()),
            (Message::user(PROMPT_TEXT.into()), CaudraId::generate()),
        ]);
        let started = message_started;
        client.observe(
            session,
            &started(CaudraId::generate()),
            None,
            Epoch::default(),
        );
        let long = delta(&"x".repeat(MAX_DELTA_BYTES));
        for _ in 0..BLOCKING_DELTAS {
            client.observe(session, &long, None, Epoch::default());
        }
        client.observe(session, &started(first), Some(&mirror), Epoch::default());
        for _ in 0..QUEUED_EVENTS {
            client.observe(session, &delta(AFTER), None, Epoch::default());
        }
        compact(&mut history);
        client.observe(session, &compaction_done(), Some(&mirror), COMPACTED);

        let mut drained = first_server.try_clone().unwrap();
        let draining =
            thread::spawn(move || while read_frame::<TerminalFrame>(&mut drained).is_ok() {});
        until_drained(&client);
        first_server.shutdown(Shutdown::Both).unwrap();
        draining.join().unwrap();
        until_streaming(&client, false);
        let (mut second_server, _) = welcome(&listener);
        until_streaming(&client, true);
        client.observe(session, &started(second), Some(&mirror), COMPACTED);
        client.observe(session, &delta(AFTER_RESTART), Some(&mirror), COMPACTED);

        assert_eq!(
            streamed_until(&mut second_server, session, |event| matches!(
                event,
                StreamEvent::Text { .. }
            )),
            [
                StreamEvent::MessageStarted { message: first },
                StreamEvent::MessageStarted { message: second },
                StreamEvent::Text {
                    message: second,
                    text: AFTER_RESTART.to_owned(),
                },
            ]
        );
    }

    /// R6-Z1, R7-W3: a revert gives what stays no new ids, but carries the
    /// session a generation on, which the agent it restarts produces in, and
    /// that fences what streamed before it as a compaction does: a late
    /// follower is told the prompt given since, in the newer epoch, and not
    /// the one reverted.
    #[test]
    fn a_revert_fences_what_was_observed_before_it() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome_following(&listener, false);
        until_streaming(&client, true);
        let (first, second, given) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );
        let (mut history, mirror) = history_of(vec![(
            Message::user(PROMPT_TEXT.into()),
            CaudraId::generate(),
        )]);
        let started = message_started;
        client.observe(session, &started(first), Some(&mirror), Epoch::default());

        history.truncate(0);
        history = history.with_rewrite_generation(REVERTED.0);
        history.push_in(Message::user(QUEUED_TEXT.into()), given);
        client.observe(session, &started(second), Some(&mirror), REVERTED);

        assert_eq!(
            followed_late_in(&client, &mut server, session, 2),
            [
                (
                    REVERTED,
                    StreamEvent::Prompt {
                        message: given,
                        text: QUEUED_TEXT.to_owned(),
                    }
                ),
                (REVERTED, StreamEvent::MessageStarted { message: second }),
            ]
        );
    }

    /// R7-W1: what the agent said before it compacted goes in the epoch it
    /// said it in, even once the compaction is mirrored, and saved, before
    /// the event loop takes it off the agent's queue, so a server that read
    /// the compaction drops it; what it says after goes in the newer one.
    #[test]
    fn an_event_goes_in_the_epoch_the_agent_produced_it_in() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome(&listener);
        until_streaming(&client, true);
        let (before, after) = (CaudraId::generate(), CaudraId::generate());
        let (mut history, mirror) = history_of(vec![
            (Message::user(QUEUED_TEXT.into()), CaudraId::generate()),
            (calling(ENDED_CALL), CaudraId::generate()),
            (Message::user(PROMPT_TEXT.into()), CaudraId::generate()),
        ]);
        let started = message_started;
        compact(&mut history);

        client.observe(session, &started(before), Some(&mirror), Epoch::default());
        client.observe(session, &delta(AFTER), Some(&mirror), Epoch::default());
        let said_before = epochs(&mut server, 2);
        client.observe(session, &compaction_done(), Some(&mirror), COMPACTED);
        client.observe(session, &started(after), Some(&mirror), COMPACTED);
        let said_after = epochs(&mut server, 2);

        assert_eq!(said_before, [Epoch::default(); 2]);
        assert_eq!(said_after, [COMPACTED; 2]);
    }

    /// The epochs of the next `count` events `server` is streamed.
    fn epochs(server: &mut UnixStream, count: usize) -> Vec<Epoch> {
        (0..count)
            .map(|_| match next_event(server).unwrap() {
                TerminalFrame::Event { epoch, .. } => epoch,
                other => panic!("only events stream: {other:?}"),
            })
            .collect()
    }

    /// R5-Y3: a compaction gives the prompt the turn answers a new id, which
    /// starts the turn in flight anew: a server that follows late is told
    /// neither the prompt under its old id nor its copy, which storage shows
    /// once it saves the compaction.
    #[test]
    fn a_compaction_starts_the_turn_in_flight_anew() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome_following(&listener, false);
        until_streaming(&client, true);
        let (first, second) = (CaudraId::generate(), CaudraId::generate());
        let (mut history, mirror) = history_of(vec![
            (Message::user(QUEUED_TEXT.into()), CaudraId::generate()),
            (calling(ENDED_CALL), CaudraId::generate()),
            (Message::user(PROMPT_TEXT.into()), CaudraId::generate()),
        ]);
        let started = message_started;
        client.observe(session, &started(first), Some(&mirror), Epoch::default());

        compact(&mut history);
        client.observe(session, &compaction_done(), Some(&mirror), COMPACTED);
        client.observe(session, &started(second), Some(&mirror), COMPACTED);
        client.observe(session, &delta(AFTER), Some(&mirror), COMPACTED);

        assert_eq!(
            followed_late(&client, &mut server, session, 2),
            [
                StreamEvent::MessageStarted { message: second },
                StreamEvent::Text {
                    message: second,
                    text: AFTER.to_owned(),
                },
            ]
        );
    }

    /// R5-Y3: what a save hands storage is no longer told to a server that
    /// follows late: the prompt and the message's text go, and the call
    /// still running stays.
    #[test]
    fn what_storage_saved_is_not_told_to_a_late_follower() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome_following(&listener, false);
        until_streaming(&client, true);
        let message = CaudraId::generate();
        let (mut history, mirror) = history_of(vec![(
            Message::user(PROMPT_TEXT.into()),
            CaudraId::generate(),
        )]);
        client.observe(
            session,
            &message_started(message),
            Some(&mirror),
            Epoch::default(),
        );
        client.observe(session, &delta(AFTER), Some(&mirror), Epoch::default());
        client.observe(
            session,
            &tool_start(RUNNING_CALL),
            Some(&mirror),
            Epoch::default(),
        );
        history.push_in(calling(RUNNING_CALL), message);

        client.saved(session, history.active_items());
        client.observe(
            session,
            &tool_done(RUNNING_CALL),
            Some(&mirror),
            Epoch::default(),
        );

        assert_eq!(
            followed_late(&client, &mut server, session, 3),
            [
                StreamEvent::MessageStarted { message },
                StreamEvent::ToolStarted {
                    id: RUNNING_CALL.to_owned(),
                    name: TOOL_NAME.to_owned(),
                },
                StreamEvent::ToolEnded {
                    id: RUNNING_CALL.to_owned(),
                    failed: true,
                },
            ]
        );
    }

    /// R2-W3: a server that starts following once a message streamed far
    /// more than a frame takes is told all of it, in pieces, on the same
    /// connection, which goes on.
    #[test]
    fn a_late_follower_is_told_a_long_unsaved_message_whole() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome_following(&listener, false);
        until_streaming(&client, true);
        let message = CaudraId::generate();
        client.observe(session, &message_started(message), None, Epoch::default());
        let long = "x".repeat(LONG_TEXT_BYTES);
        for part in long.as_bytes().chunks(MAX_DELTA_BYTES) {
            client.observe(
                session,
                &delta(str::from_utf8(part).unwrap()),
                None,
                Epoch::default(),
            );
        }

        let followed = ServerFrame::Followed {
            sessions: vec![session],
            refused: Vec::new(),
        };
        write_frame(&mut server, &followed).unwrap();

        assert_eq!(streamed_text(&mut server, session, long.len()), long);
        client.observe(session, &delta(AFTER), None, Epoch::default());
        assert_eq!(streamed_text(&mut server, session, AFTER.len()), AFTER);
    }

    /// R2-W3: a delta that escapes to more than a frame takes streams whole,
    /// and the connection goes on.
    #[test]
    fn a_delta_of_control_characters_streams_whole() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (mut server, _) = welcome(&listener);
        until_streaming(&client, true);
        let message = CaudraId::generate();
        client.observe(session, &message_started(message), None, Epoch::default());
        let control = CONTROL.repeat(MAX_DELTA_BYTES);

        client.observe(session, &delta(&control), None, Epoch::default());

        assert_eq!(streamed_text(&mut server, session, control.len()), control);
        client.observe(session, &delta(AFTER), None, Epoch::default());
        assert_eq!(streamed_text(&mut server, session, AFTER.len()), AFTER);
    }

    /// R2-W6: a server that answers a byte at a time cannot hold the client
    /// past its handshake, though each byte comes well within it.
    #[test]
    fn a_server_that_answers_a_byte_at_a_time_is_given_up_within_the_handshake() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let _client = following_within(&dir, &socket, session, SLOW_HANDSHAKE);
        let mut server = accept(&listener);

        server.write_all(SWITCHING).unwrap();
        let mut trickled = 0;
        while server.write_all(b"x").is_ok() {
            trickled += 1;
            assert!(
                trickled < TRICKLED_AT_MOST,
                "the client waited for {trickled} bytes"
            );
            thread::sleep(TRICKLE);
        }
    }

    /// R2-W6: what waits for a server that stopped reading is bounded by its
    /// bytes, not only by how many events it is.
    #[test]
    fn the_queue_holds_at_most_its_bytes() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let session = CaudraId::generate();
        let client = following(&dir, &socket, session);
        let (_server, _) = welcome(&listener);
        until_streaming(&client, true);
        client.observe(
            session,
            &message_started(CaudraId::generate()),
            None,
            Epoch::default(),
        );
        let long = delta(&"x".repeat(MAX_DELTA_BYTES));

        for _ in 0..FLOODED_DELTAS {
            client.observe(session, &long, None, Epoch::default());
        }

        let queued = client.queue.len() * MAX_DELTA_BYTES;
        assert!(queued <= QUEUED_BYTES, "{queued} bytes queued");
    }
}
