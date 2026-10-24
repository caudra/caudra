use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use flume::{Receiver, Sender};
#[cfg(test)]
use serde_json::Value;

use super::Line;

pub(crate) enum Frame {
    /// One message. A `flush` one reaches the client in a write of its own
    /// ahead of whatever was queued after it.
    Line { line: Line, flush: bool },
    /// One message of a stored conversation the client asked to load.
    Replay(Line),
    /// The writer stops once everything ahead of it is written.
    End,
}

impl Frame {
    #[cfg(test)]
    pub(crate) fn message(&self) -> Value {
        match self {
            Self::Line { line, .. } | Self::Replay(line) => {
                serde_json::from_str(line).expect("every frame is JSON")
            }
            Self::End => Value::Null,
        }
    }
}

/// How many bytes one connection's queue holds, against what it may hold.
/// The client asked for every replay it is sent, so only the rest counts
/// against its budget.
struct Load {
    live: AtomicUsize,
    replay: AtomicUsize,
    budget: usize,
    overrun: AtomicBool,
    cut: Sender<()>,
}

impl Load {
    fn unread(&self) -> usize {
        self.live.load(Ordering::Relaxed) + self.replay.load(Ordering::Relaxed)
    }

    /// Whether the budget could refuse a replay, which `usize::MAX` never
    /// does: every count saturates within it.
    fn bounded(&self) -> bool {
        self.budget < usize::MAX
    }
}

/// The bytes of the lines one write handed the client.
#[derive(Default)]
pub(crate) struct Written {
    pub(crate) live: usize,
    pub(crate) replay: usize,
}

/// One connection's frames, in the order its client reads them. A push never
/// waits: a connection whose live frames outgrow its budget is cut off and
/// sent nothing more.
#[derive(Clone)]
pub(super) struct Queue {
    frames: Sender<Frame>,
    load: Arc<Load>,
}

impl Queue {
    /// A queue holding at most `budget` bytes of live frames its client has
    /// not taken yet, and the writer's end of it.
    pub(super) fn new(budget: usize) -> (Self, Frames) {
        let (frames, queue) = flume::unbounded();
        let (cut, cut_rx) = flume::bounded(1);
        let load = Arc::new(Load {
            live: AtomicUsize::new(0),
            replay: AtomicUsize::new(0),
            budget,
            overrun: AtomicBool::new(false),
            cut,
        });
        let writer = Frames {
            queue,
            load: Arc::clone(&load),
            cut: cut_rx,
        };
        (Self { frames, load }, writer)
    }

    /// Whether `line` was queued, which it is not once the connection is cut
    /// off.
    pub(super) fn push(&self, line: &Line, flush: bool) -> bool {
        let load = &self.load;
        if self.cut_off() {
            return false;
        }
        let live = load.live.fetch_add(line.len(), Ordering::Relaxed) + line.len();
        if live > load.budget {
            load.live.fetch_sub(line.len(), Ordering::Relaxed);
            load.overrun.store(true, Ordering::Relaxed);
            let _ = load.cut.try_send(());
            return false;
        }
        let _ = self.frames.send(Frame::Line {
            line: Arc::clone(line),
            flush,
        });
        true
    }

    /// Queues a stored conversation the client asked to load, whatever its
    /// size, so a client that keeps reading loads any conversation.
    pub(super) fn replay(&self, lines: &[Line]) {
        if self.cut_off() {
            return;
        }
        for line in lines {
            self.load.replay.fetch_add(line.len(), Ordering::Relaxed);
            let _ = self.frames.send(Frame::Replay(Arc::clone(line)));
        }
    }

    /// Counts `bytes` of a replay the client is to be sent, unless it is
    /// already behind on its replays.
    pub(super) fn reserve(&self, bytes: usize) -> Option<Reserved> {
        let budget = self.load.budget;
        self.load
            .replay
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |replay| {
                (replay <= budget).then_some(replay.saturating_add(bytes))
            })
            .ok()?;
        Some(Reserved {
            queue: self.clone(),
            bytes,
            lines: Vec::new(),
        })
    }

    /// Whether the client has more of the conversations it loaded left to
    /// read than its budget, counting those it is about to be sent.
    pub(super) fn behind_on_replays(&self) -> bool {
        self.load.replay.load(Ordering::Relaxed) > self.load.budget
    }

    #[cfg(test)]
    pub(super) fn replays_counted(&self) -> usize {
        self.load.replay.load(Ordering::Relaxed)
    }

    pub(super) fn cut_off(&self) -> bool {
        self.load.overrun.load(Ordering::Relaxed)
    }

    /// What the client left unread, once it was cut off.
    pub(super) fn fell_behind(&self) -> Option<usize> {
        self.cut_off().then(|| self.load.unread())
    }

    pub(super) fn end(&self) {
        let _ = self.frames.send(Frame::End);
    }
}

/// A replay counted against its connection's budget ahead of being queued,
/// so loads starting side by side each count the others'. Dropped unqueued,
/// it counts no more.
pub(super) struct Reserved {
    queue: Queue,
    /// What it counts until its lines are queued, which their client's
    /// reading then uncounts.
    bytes: usize,
    lines: Vec<Line>,
}

impl Reserved {
    /// Counts `bytes` instead, unless the client is already behind on its
    /// other replays.
    pub(super) fn recount(mut self, bytes: usize) -> Option<Self> {
        let budget = self.queue.load.budget;
        let counted = self.bytes;
        self.queue
            .load
            .replay
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |replay| {
                let others = replay - counted;
                (others <= budget).then_some(others.saturating_add(bytes))
            })
            .ok()?;
        self.bytes = bytes;
        Some(self)
    }

    pub(super) fn bounded(&self) -> bool {
        self.queue.load.bounded()
    }

    /// Holds `lines` to queue, counted in place of what it counted.
    pub(super) fn hold(&mut self, lines: Vec<Line>) {
        let bytes = lines.iter().map(|line| line.len()).sum();
        let replay = &self.queue.load.replay;
        replay.fetch_add(bytes, Ordering::Relaxed);
        replay.fetch_sub(self.bytes, Ordering::Relaxed);
        self.bytes = bytes;
        self.lines = lines;
    }

    /// Queues the lines it holds, unless the connection was cut off or
    /// closed meanwhile; then it counts no more.
    pub(super) fn queue(mut self) {
        if self.queue.cut_off() || self.queue.frames.is_disconnected() {
            return;
        }
        for line in mem::take(&mut self.lines) {
            let _ = self.queue.frames.send(Frame::Replay(line));
        }
        self.bytes = 0;
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.queue
            .load
            .replay
            .fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// The writer's end of one connection's queue.
pub(crate) struct Frames {
    pub(crate) queue: Receiver<Frame>,
    load: Arc<Load>,
    cut: Receiver<()>,
}

impl Frames {
    /// Settles once the live frames outgrew the budget.
    pub(crate) async fn cut(&self) {
        let _ = self.cut.recv_async().await;
    }

    /// The client took `written`.
    pub(crate) fn wrote(&self, written: &Written) {
        self.load.live.fetch_sub(written.live, Ordering::Relaxed);
        self.load
            .replay
            .fetch_sub(written.replay, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        self.load.unread()
    }
}
