use std::cell::OnceCell;
use std::mem;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use flume::{Receiver, Sender};
#[cfg(test)]
use serde_json::Value;

use super::Line;
use super::shape::{self, Outcome, Routable};
use crate::structured::{self, Legacy};
use crate::transport::UNLIMITED_LINE_BYTES;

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
    structured: AtomicBool,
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

/// What reached one connection's queue of a line sent to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pushed {
    /// Queued as it is, or shown in less.
    Queued,
    /// Queued as a stand-in, which keeps what routes it but none of what it
    /// asks.
    StandIn,
    /// Not queued: what routes it is longer than the connection's line limit.
    Undeliverable,
    /// Not queued: the connection is cut off.
    CutOff,
}

/// A line as each connection it goes to takes it, shaped once for each line
/// limit it is longer than, so connections that share a limit share the
/// lines and the work. Each limit's lines take no more than the most room
/// any connection with that limit has. A connection whose limit leaves no
/// line its routing is not sent it, whether or not it fits.
pub(super) struct Shaped<'a> {
    line: &'a Line,
    fitted: Vec<Fit>,
    /// What [`shape::routable`] found of the line; `None` where none of
    /// those it was shaped for has a line limit.
    routable: Option<Option<Routable>>,
}

/// A line shaped for one line limit.
struct Fit {
    max_line: usize,
    routable: Routable,
    lines: Vec<Line>,
    outcome: Outcome,
    bytes: usize,
    /// The line in one shortened line, for a connection whose room no
    /// longer takes the split, made once the first such one is sent it.
    shortened: OnceCell<Shortened>,
}

struct Shortened {
    lines: Vec<Line>,
    outcome: Outcome,
    bytes: usize,
}

/// The connections sharing one line limit and the most room any has.
struct Rooms {
    max_line: usize,
    most: usize,
}

/// What a connection with `max_line` is sent of a line.
enum Lines<'s> {
    Whole,
    Fitted(&'s Fit),
    Unroutable,
}

impl<'a> Shaped<'a> {
    /// `line` live, for each of `queues`.
    pub(super) fn live<'q>(line: &'a Line, queues: impl IntoIterator<Item = &'q Queue>) -> Self {
        let mut routable = None;
        let mut limits: Vec<Rooms> = Vec::new();
        for queue in queues {
            if !queue.limited() {
                continue;
            }
            if routable
                .get_or_insert_with(|| shape::routable(line))
                .is_none()
            {
                return Self {
                    line,
                    fitted: Vec::new(),
                    routable,
                };
            }
            if line.len() <= queue.max_line {
                continue;
            }
            let room = queue.room();
            match limits
                .iter_mut()
                .find(|rooms| rooms.max_line == queue.max_line)
            {
                Some(rooms) => rooms.most = rooms.most.max(room),
                None => limits.push(Rooms {
                    max_line: queue.max_line,
                    most: room,
                }),
            }
        }
        let fitted = routable.flatten().map_or_else(Vec::new, |routable| {
            limits
                .into_iter()
                .map(|rooms| {
                    let (lines, outcome) = shaped(line, routable, rooms.max_line, rooms.most);
                    Fit {
                        max_line: rooms.max_line,
                        routable,
                        bytes: lines.iter().map(|line| line.len()).sum(),
                        lines,
                        outcome,
                        shortened: OnceCell::new(),
                    }
                })
                .collect()
        });
        Self {
            line,
            fitted,
            routable,
        }
    }

    /// Whether what routes the line is within what a connection with a line
    /// limit takes; `None` where none of those it was shaped for has one.
    pub(super) fn routable(&self) -> Option<bool> {
        self.routable.map(|routable| routable.is_some())
    }

    fn lines_for(&self, queue: &Queue) -> Lines<'_> {
        if queue.limited() && self.routable == Some(None) {
            return Lines::Unroutable;
        }
        if self.line.len() <= queue.max_line {
            return Lines::Whole;
        }
        self.fitted
            .iter()
            .find(|fit| fit.max_line == queue.max_line)
            .map_or(Lines::Unroutable, Lines::Fitted)
    }
}

impl Fit {
    /// The line in one shortened line, made once.
    fn shortened(&self, line: &str) -> &Shortened {
        self.shortened.get_or_init(|| {
            let (lines, outcome) = shaped(line, self.routable, self.max_line, 0);
            Shortened {
                bytes: lines.iter().map(|line| line.len()).sum(),
                lines,
                outcome,
            }
        })
    }
}

fn shaped(line: &str, routable: Routable, max_line: usize, room: usize) -> (Vec<Line>, Outcome) {
    let fitted = shape::fit(line, routable, max_line, room);
    let lines = fitted.lines.into_iter().map(Line::from).collect();
    (lines, fitted.outcome)
}

/// The lines of a replay as each connection they go to takes them, shaped
/// once for each line limit, which leaves out every line whose routing it
/// cannot read or that takes more than a connection with a limit takes.
pub(super) struct ShapedReplay<'a> {
    lines: &'a [Line],
    fitted: Vec<(usize, Vec<Line>)>,
}

impl<'a> ShapedReplay<'a> {
    /// `lines` for connections taking lines of at most `limits` bytes.
    pub(super) fn new(lines: &'a [Line], limits: impl IntoIterator<Item = usize>) -> Self {
        let mut fitted: Vec<(usize, Vec<Line>)> = Vec::new();
        let routing = OnceCell::new();
        for max_line in limits {
            if max_line == UNLIMITED_LINE_BYTES
                || fitted.iter().any(|(limit, _)| *limit == max_line)
            {
                continue;
            }
            let routing: &Vec<Option<Routable>> =
                routing.get_or_init(|| lines.iter().map(|line| shape::routable(line)).collect());
            let mut shaped = Vec::with_capacity(lines.len());
            for (line, routable) in lines.iter().zip(routing) {
                let Some(routable) = *routable else {
                    continue;
                };
                if line.len() <= max_line {
                    shaped.push(Arc::clone(line));
                } else {
                    shaped.extend(
                        shape::fit(line, routable, max_line, usize::MAX)
                            .lines
                            .into_iter()
                            .map(Line::from),
                    );
                }
            }
            fitted.push((max_line, shaped));
        }
        Self { lines, fitted }
    }

    fn lines_for(&self, max_line: usize) -> &[Line] {
        self.fitted
            .iter()
            .find(|(limit, _)| *limit == max_line)
            .map_or(self.lines, |(_, lines)| lines.as_slice())
    }
}

/// One connection's frames, in the order its client reads them, each a line
/// its client takes: one longer is queued as the lines [`shape::fit`] fits
/// it in, which are what counts against the budget. A push never waits: a
/// connection whose live frames outgrow its budget is cut off and sent
/// nothing more.
#[derive(Clone)]
pub(super) struct Queue {
    frames: Sender<Frame>,
    load: Arc<Load>,
    max_line: usize,
}

impl Queue {
    /// A queue holding at most `budget` bytes of live frames its client has
    /// not taken yet, each at most `max_line` long, and the writer's end of
    /// it.
    pub(super) fn new(budget: usize, max_line: usize) -> (Self, Frames) {
        let (frames, queue) = flume::unbounded();
        let (cut, cut_rx) = flume::bounded(1);
        let load = Arc::new(Load {
            live: AtomicUsize::new(0),
            replay: AtomicUsize::new(0),
            budget,
            overrun: AtomicBool::new(false),
            cut,
            structured: AtomicBool::new(false),
        });
        let writer = Frames {
            queue,
            load: Arc::clone(&load),
            cut: cut_rx,
        };
        (
            Self {
                frames,
                load,
                max_line,
            },
            writer,
        )
    }

    pub(super) fn max_line(&self) -> usize {
        self.max_line
    }

    pub(super) fn structured(&self, enabled: bool) {
        self.load.structured.store(enabled, Ordering::Relaxed);
    }

    pub(super) fn renders_html(&self) -> bool {
        self.load.structured.load(Ordering::Relaxed) && !self.cut_off()
    }

    /// Whether its lines are limited, as every connection's but stdio's are.
    pub(super) fn limited(&self) -> bool {
        self.max_line != UNLIMITED_LINE_BYTES
    }

    /// What the live frames may take before the connection is cut off.
    fn room(&self) -> usize {
        self.load
            .budget
            .saturating_sub(self.load.live.load(Ordering::Relaxed))
    }

    pub(super) fn hold_live(&self, bytes: usize) -> Option<HeldLive> {
        self.load
            .live
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |held| {
                let total = held.checked_add(bytes)?;
                (total <= self.load.budget).then_some(total)
            })
            .ok()?;
        Some(HeldLive {
            load: Arc::clone(&self.load),
            bytes,
        })
    }

    /// Queues `line` as this connection takes it, shaped for it alone.
    pub(super) fn push_line(&self, line: &Line, flush: bool) -> Pushed {
        self.push(&Shaped::live(line, [self]), flush)
    }

    /// Queues the lines `shaped` holds for this connection, unless it is cut
    /// off, or none of it can reach the connection. Each is admitted against
    /// the room left as it is counted: a split that no longer fits is sent
    /// in one shortened line instead, and the connection is cut off only
    /// where even that takes more than its budget.
    pub(super) fn push(&self, shaped: &Shaped<'_>, flush: bool) -> Pushed {
        if self.load.structured.load(Ordering::Relaxed) {
            if let Some(line) = structured::media_projection(shaped.line) {
                return self.push_shaped(&Shaped::live(&line, [self]), flush);
            }
            return self.push_shaped(shaped, flush);
        }
        match structured::legacy(shaped.line) {
            Legacy::Unchanged => self.push_shaped(shaped, flush),
            Legacy::Dropped => Pushed::Queued,
            Legacy::Stripped(line) => self.push_shaped(&Shaped::live(&line, [self]), flush),
        }
    }

    fn push_shaped(&self, shaped: &Shaped<'_>, flush: bool) -> Pushed {
        if self.cut_off() {
            return Pushed::CutOff;
        }
        let admitted = match shaped.lines_for(self) {
            Lines::Unroutable => return Pushed::Undeliverable,
            Lines::Whole => self
                .admit(shaped.line.len())
                .then_some((slice::from_ref(shaped.line), Outcome::Delivered)),
            Lines::Fitted(fit) => self.admit_fitted(fit, shaped.line),
        };
        let Some((lines, outcome)) = admitted else {
            self.load.overrun.store(true, Ordering::Relaxed);
            let _ = self.load.cut.try_send(());
            return Pushed::CutOff;
        };
        if outcome == Outcome::Undeliverable {
            return Pushed::Undeliverable;
        }
        for line in lines {
            let _ = self.frames.send(Frame::Line {
                line: Arc::clone(line),
                flush,
            });
        }
        match outcome {
            Outcome::Replaced => Pushed::StandIn,
            Outcome::Delivered | Outcome::Undeliverable => Pushed::Queued,
        }
    }

    /// The lines of `fit` this connection's room takes now, counted: the
    /// split where it fits, else the line shortened, if that does.
    fn admit_fitted<'f>(&self, fit: &'f Fit, line: &str) -> Option<(&'f [Line], Outcome)> {
        if fit.outcome == Outcome::Undeliverable {
            return Some((&[], Outcome::Undeliverable));
        }
        if self.admit(fit.bytes) {
            return Some((&fit.lines, fit.outcome));
        }
        if fit.lines.len() < 2 {
            return None;
        }
        let shortened = fit.shortened(line);
        if shortened.outcome == Outcome::Undeliverable {
            return Some((&[], Outcome::Undeliverable));
        }
        self.admit(shortened.bytes)
            .then_some((&shortened.lines, shortened.outcome))
    }

    /// Counts `bytes` more live, unless that takes more than the budget.
    fn admit(&self, bytes: usize) -> bool {
        let budget = self.load.budget;
        self.load
            .live
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |live| {
                let counted = live.saturating_add(bytes);
                (counted <= budget).then_some(counted)
            })
            .is_ok()
    }

    /// Queues a stored conversation the client asked to load, whatever its
    /// size, so a client that keeps reading loads any conversation.
    pub(super) fn replay(&self, replay: &ShapedReplay<'_>) {
        if self.cut_off() {
            return;
        }
        for line in self.replay_projection(replay) {
            self.load.replay.fetch_add(line.len(), Ordering::Relaxed);
            let _ = self.frames.send(Frame::Replay(line));
        }
    }

    fn replay_projection(&self, replay: &ShapedReplay<'_>) -> Vec<Line> {
        if self.load.structured.load(Ordering::Relaxed) {
            let lines: Vec<_> = replay
                .lines
                .iter()
                .map(|line| structured::media_projection(line).unwrap_or_else(|| Arc::clone(line)))
                .collect();
            return ShapedReplay::new(&lines, [self.max_line])
                .lines_for(self.max_line)
                .to_vec();
        }
        let lines: Vec<_> = replay
            .lines
            .iter()
            .filter_map(|line| match structured::legacy(line) {
                Legacy::Unchanged => Some(Arc::clone(line)),
                Legacy::Dropped => None,
                Legacy::Stripped(line) => Some(line),
            })
            .collect();
        ShapedReplay::new(&lines, [self.max_line])
            .lines_for(self.max_line)
            .to_vec()
    }

    /// Queues `lines` of a replay as this connection takes them, shaped for
    /// it alone.
    pub(super) fn replay_lines(&self, lines: &[Line]) {
        self.replay(&ShapedReplay::new(lines, [self.max_line]));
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

pub(super) struct HeldLive {
    load: Arc<Load>,
    bytes: usize,
}

impl Drop for HeldLive {
    fn drop(&mut self) {
        self.load.live.fetch_sub(self.bytes, Ordering::Relaxed);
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

    pub(super) fn max_line(&self) -> usize {
        self.queue.max_line
    }

    /// Holds the lines of `replay` to queue as their client takes them,
    /// counted in place of what it counted.
    pub(super) fn hold(&mut self, replay: &ShapedReplay<'_>) {
        let lines = self.queue.replay_projection(replay);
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

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const MAX_LINE: usize = 1024;
    /// Past the 128 levels serde parses, in fewer bytes than [`MAX_LINE`].
    const NESTING: usize = 200;
    const TEXT_BYTES: usize = 4 * MAX_LINE;
    /// Room for less than a split of [`TEXT_BYTES`] takes.
    const TIGHT_BUDGET: usize = 2 * MAX_LINE;

    /// A replay longer than its client takes is queued and counted as the
    /// lines it fits in.
    fn chunk() -> Line {
        let chunk = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "x".repeat(TEXT_BYTES) },
                },
            },
        });
        Line::from(chunk.to_string())
    }

    #[test]
    fn a_replay_is_queued_as_the_lines_its_client_takes() {
        let (queue, frames) = Queue::new(usize::MAX, MAX_LINE);

        queue.replay_lines(&[chunk()]);

        let lines = replayed(&frames);
        assert!(lines.len() > 1, "{}", lines.len());
        assert!(lines.iter().all(|line| line.len() <= MAX_LINE));
        assert_eq!(
            frames.queued(),
            lines.iter().map(|line| line.len()).sum::<usize>()
        );
    }

    /// Of two connections sharing a line limit, the one with room for a
    /// split is sent it, and the one without is sent the line cut short in
    /// one line rather than being cut off.
    #[test]
    fn a_connection_without_room_for_a_split_is_sent_it_unsplit() {
        let (roomy, roomy_frames) = Queue::new(usize::MAX, MAX_LINE);
        let (tight, tight_frames) = Queue::new(TIGHT_BUDGET, MAX_LINE);
        let line = chunk();

        let shaped = Shaped::live(&line, [&roomy, &tight]);

        assert_eq!(roomy.push(&shaped, false), Pushed::Queued);
        assert_eq!(tight.push(&shaped, false), Pushed::Queued);
        assert!(roomy_frames.queue.len() > 1, "{}", roomy_frames.queue.len());
        assert_eq!(tight_frames.queue.len(), 1);
        assert!(!tight.cut_off());
        assert!(tight_frames.queued() <= MAX_LINE);
    }

    /// Room for a split of [`TEXT_BYTES`] when shaped, all but
    /// [`ROOM_LEFT`] of which other lines then take.
    const SPLIT_BUDGET: usize = 8 * MAX_LINE;
    const FILLER: usize = MAX_LINE;
    /// What `{"x":""}` takes around a filler's text.
    const FILLER_OVERHEAD: usize = 8;
    const ROOM_LEFT: usize = 2 * MAX_LINE;

    fn replayed(frames: &Frames) -> Vec<Line> {
        frames
            .queue
            .try_iter()
            .map(|frame| match frame {
                Frame::Replay(line) => line,
                Frame::Line { .. } | Frame::End => panic!("only replays were queued"),
            })
            .collect()
    }

    fn live_lines(frames: &Frames) -> Vec<Line> {
        frames
            .queue
            .try_iter()
            .map(|frame| match frame {
                Frame::Line { line, .. } => line,
                Frame::Replay(_) | Frame::End => panic!("only live lines were queued"),
            })
            .collect()
    }

    /// A split admitted against the room left when it is pushed: one that
    /// no longer fits arrives as one shortened line and the connection
    /// stays, while one whose room takes not even that is cut off.
    #[test_case(SPLIT_BUDGET - ROOM_LEFT, Pushed::Queued ; "room_for_the_shortened_line")]
    #[test_case(SPLIT_BUDGET, Pushed::CutOff ; "room_for_nothing")]
    fn a_split_the_room_left_no_longer_takes_is_sent_shortened(taken: usize, pushed: Pushed) {
        let (queue, frames) = Queue::new(SPLIT_BUDGET, MAX_LINE);
        let line = chunk();
        let shaped = Shaped::live(&line, [&queue]);
        let filler = Line::from(json!({ "x": "x".repeat(FILLER - FILLER_OVERHEAD) }).to_string());
        for _ in 0..taken / FILLER {
            assert_eq!(queue.push_line(&filler, false), Pushed::Queued);
        }
        let filled = live_lines(&frames).len();

        assert_eq!(queue.push(&shaped, false), pushed);

        let sent = live_lines(&frames);
        assert_eq!(filled, taken / FILLER);
        assert_eq!(queue.cut_off(), pushed == Pushed::CutOff);
        if pushed == Pushed::Queued {
            let [shortened] = sent.as_slice() else {
                panic!("one line: {}", sent.len());
            };
            assert!(shortened.len() <= ROOM_LEFT);
            assert!(shortened.contains(shape::NOT_SHOWN_IN_THE_BROWSER));
        } else {
            assert!(sent.is_empty());
        }
    }

    /// A chunk whose message id takes more than any connection with a line
    /// limit takes.
    fn routed_past_the_cap() -> Line {
        let chunk = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "m".repeat(shape::MAX_ROUTING_BYTES + 1),
                    "content": { "type": "text", "text": "x" },
                },
            },
        });
        Line::from(chunk.to_string())
    }

    /// A line routed past the cap reaches no connection with a line limit,
    /// though it fits, and every connection without one.
    #[test]
    fn a_line_routed_past_the_cap_reaches_only_unlimited_connections() {
        let line = routed_past_the_cap();
        let (limited, limited_frames) = Queue::new(usize::MAX, 2 * line.len());
        let (unlimited, unlimited_frames) = Queue::new(usize::MAX, UNLIMITED_LINE_BYTES);

        let shaped = Shaped::live(&line, [&limited, &unlimited]);

        assert_eq!(limited.push(&shaped, false), Pushed::Undeliverable);
        assert_eq!(unlimited.push(&shaped, false), Pushed::Queued);
        assert_eq!(shaped.routable(), Some(false));
        assert!(limited_frames.queue.is_empty());
        assert_eq!(limited_frames.queued(), 0);
        assert_eq!(live_lines(&unlimited_frames), [line]);
    }

    /// A replay leaves out, for a connection with a line limit, each line
    /// routed past the cap, and keeps every line for one without.
    #[test_case(MAX_LINE * 64, 1 ; "limited")]
    #[test_case(UNLIMITED_LINE_BYTES, 2 ; "unlimited")]
    fn a_replay_leaves_out_lines_routed_past_the_cap(max_line: usize, kept: usize) {
        let (queue, frames) = Queue::new(usize::MAX, max_line);
        let fits = Line::from("{}");

        queue.replay_lines(&[routed_past_the_cap(), Arc::clone(&fits)]);

        let replayed = replayed(&frames);
        assert_eq!(replayed.len(), kept);
        assert_eq!(replayed.last(), Some(&fits));
    }

    /// A tool call, shorter than [`MAX_LINE`], whose input nests past what
    /// serde parses, and the same line, but for its last byte, which leaves
    /// its routing unreadable.
    fn deep_and_malformed() -> (Line, Line) {
        let input = format!("{}{}", "[".repeat(NESTING), "]".repeat(NESTING));
        let deep = format!(
            r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s","update":{{"sessionUpdate":"tool_call","toolCallId":"c","title":"t","rawInput":{input}}}}}}}"#
        );
        let malformed = format!("{} ", &deep[..deep.len() - 1]);
        assert!(deep.len() < MAX_LINE);
        (Line::from(deep), Line::from(malformed))
    }

    /// A line whose routing cannot be read reaches no connection with a line
    /// limit, however short, while one as short nested past what serde
    /// parses does; a connection without a limit is sent both.
    #[test_case(MAX_LINE, false ; "limited")]
    #[test_case(UNLIMITED_LINE_BYTES, true ; "unlimited")]
    fn a_short_line_whose_routing_cannot_be_read_is_sent_only_without_a_limit(
        max_line: usize,
        malformed_sent: bool,
    ) {
        let (queue, frames) = Queue::new(usize::MAX, max_line);
        let (deep, malformed) = deep_and_malformed();

        let pushed = [&malformed, &deep].map(|line| queue.push_line(line, false));

        let sent = if malformed_sent {
            vec![malformed, Arc::clone(&deep)]
        } else {
            vec![Arc::clone(&deep)]
        };
        let malformed_pushed = if malformed_sent {
            Pushed::Queued
        } else {
            Pushed::Undeliverable
        };
        assert_eq!(pushed, [malformed_pushed, Pushed::Queued]);
        assert_eq!(live_lines(&frames), sent);
    }

    /// A replay leaves out, for a connection with a line limit, each line
    /// whose routing cannot be read, however short, and keeps one as short
    /// nested past what serde parses; one without a limit is sent both.
    #[test_case(MAX_LINE, false ; "limited")]
    #[test_case(UNLIMITED_LINE_BYTES, true ; "unlimited")]
    fn a_replay_leaves_out_short_lines_whose_routing_cannot_be_read(
        max_line: usize,
        malformed_sent: bool,
    ) {
        let (queue, frames) = Queue::new(usize::MAX, max_line);
        let (deep, malformed) = deep_and_malformed();

        queue.replay_lines(&[Arc::clone(&malformed), Arc::clone(&deep)]);

        let replayed = replayed(&frames);
        let sent = if malformed_sent {
            vec![malformed, deep]
        } else {
            vec![deep]
        };
        assert_eq!(replayed, sent);
    }

    #[test]
    fn a_line_its_connection_cannot_route_is_not_counted() {
        let (queue, frames) = Queue::new(usize::MAX, MAX_LINE);
        let line = Line::from("x".repeat(TEXT_BYTES));

        assert_eq!(queue.push_line(&line, false), Pushed::Undeliverable);
        assert!(frames.queue.is_empty());
        assert_eq!(frames.queued(), 0);
    }
}
