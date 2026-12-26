//! Live tool buffers on the wire.
//!
//! A [`SharedBuf`] lives on the host. An event that carries one projects it
//! as it stands, under the buffer's id, and a [`BufferFeed`] then turns each
//! later change into a [`WireBufferUpdate`]. A link follows the buffers it
//! sent through [`LinkBuffers`], woken by [`SharedBuf::observe`] beside every
//! other watcher of the buffer, until the call that writes each one settles.
//! A front end asks for an action by the buffer's id and the action's name,
//! and the host runs it only for a buffer it sent that link ([`SentBuffers`]).

use std::collections::{HashMap, VecDeque};
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use flume::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use smol::Timer;
#[cfg(test)]
use strum::VariantNames;

use super::event::WireEvent;
use super::frame::{NativeError, WireFrame};
use super::payload::{WireAsideStepKind, WireSnapshotLine};
use super::project::Project;
use super::snapshot::{WireSessionSnapshot, carried_buffer};
use super::unproject::FromWire;
use crate::agent::aside::AsideStepKind;
use crate::session::{SequencedEnvelope, SessionSnapshot};
use crate::types::{AgentEvent, BufferState, ObserverId, SharedBuf, SnapshotLine};

/// The action a buffer with a click handler offers.
pub const BUFFER_CLICK_ACTION: &str = "click";
/// The least time between two rounds of updates a link sends, so a buffer that changes
/// faster goes out as one update per round with every change since the last.
const BUFFER_UPDATE_INTERVAL: Duration = Duration::from_millis(50);

/// A live tool buffer as it stands at `revision`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireBuffer {
    pub buffer_id: u64,
    pub revision: u64,
    pub lines: Vec<WireSnapshotLine>,
    pub actions: Vec<String>,
}

impl Project for SharedBuf {
    type Wire = WireBuffer;

    fn project(&self) -> WireBuffer {
        let BufferState {
            lines, revision, ..
        } = self.state();
        WireBuffer {
            buffer_id: self.id(),
            revision,
            lines: lines.project(),
            actions: self
                .click()
                .map(|_| BUFFER_CLICK_ACTION.to_owned())
                .into_iter()
                .collect(),
        }
    }
}

/// Where a front end sends the actions of the buffers it copied from a host.
pub trait BufferHost: Send + Sync {
    fn act(&self, buffer_id: u64, action: &str, row: usize);
}

/// The click handler of a buffer a front end copied from a host that offers
/// [`BUFFER_CLICK_ACTION`]: the host runs the click, addressed by the buffer's id.
pub struct RemoteClick {
    buffer_id: u64,
    host: OnceLock<Arc<dyn BufferHost>>,
}

impl RemoteClick {
    /// Sends the click to `host`, unless a host serves it already.
    pub fn serve(&self, host: Arc<dyn BufferHost>) {
        let _ = self.host.set(host);
    }

    /// Asks the host to click the buffer at `row`. False while no host serves the copy.
    pub fn click(&self, row: usize) -> bool {
        self.host
            .get()
            .map(|host| host.act(self.buffer_id, BUFFER_CLICK_ACTION, row))
            .is_some()
    }
}

impl FromWire for SharedBuf {
    fn from_wire(wire: WireBuffer) -> Result<Self, NativeError> {
        let WireBuffer {
            buffer_id,
            revision,
            lines,
            actions,
        } = wire;
        let buffer = Self::restored(
            buffer_id,
            BufferState {
                lines: Arc::new(FromWire::from_wire(lines)?),
                revision,
                replacements: 0,
            },
        );
        if actions.iter().any(|action| action == BUFFER_CLICK_ACTION) {
            buffer.set_click(Arc::new(RemoteClick {
                buffer_id,
                host: OnceLock::new(),
            }));
        }
        Ok(buffer)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(VariantNames))]
pub enum WireBufferChange {
    Append { lines: Vec<WireSnapshotLine> },
    Replace { lines: Vec<WireSnapshotLine> },
}

/// What changed in a live buffer up to `revision`, since the update or
/// projection before it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireBufferUpdate {
    pub buffer_id: u64,
    pub revision: u64,
    pub change: WireBufferChange,
}

/// Follows one buffer from what a front end was last sent.
pub struct BufferFeed {
    buffer: Arc<SharedBuf>,
    revision: u64,
    sent: usize,
    /// `None` when the buffer had already moved past the projection the feed
    /// resumed from, so the next update replaces the lines.
    replacements: Option<u64>,
}

impl BufferFeed {
    pub fn resume(buffer: Arc<SharedBuf>, from: &WireBuffer) -> Self {
        let state = buffer.state();
        Self {
            replacements: (state.revision == from.revision).then_some(state.replacements),
            buffer,
            revision: from.revision,
            sent: from.lines.len(),
        }
    }

    /// The change since the last update, `None` when there is none.
    pub fn update(&mut self) -> Option<WireBufferUpdate> {
        let BufferState {
            lines,
            revision,
            replacements,
        } = self.buffer.state();
        if revision == self.revision {
            return None;
        }
        let appended = self.replacements == Some(replacements) && lines.len() >= self.sent;
        let change = if appended {
            WireBufferChange::Append {
                lines: lines[self.sent..].to_vec().project(),
            }
        } else {
            WireBufferChange::Replace {
                lines: lines.project(),
            }
        };
        self.revision = revision;
        self.sent = lines.len();
        self.replacements = Some(replacements);
        Some(WireBufferUpdate {
            buffer_id: self.buffer.id(),
            revision,
            change,
        })
    }

    fn moved(&self) -> bool {
        self.buffer.state().revision != self.revision
    }
}

/// What a link's encoder tells its [`LinkBuffers`] of an event it wrote.
enum BufferNotice {
    /// The event carries the live buffer `feed` follows, which call `call_id` writes.
    Published { call_id: String, feed: BufferFeed },
    /// A snapshot carries the live buffer `feed` follows, which call `call_id` still writes.
    Carried { call_id: String, feed: BufferFeed },
    /// Call `call_id` settled and writes no buffer any more.
    Settled { call_id: String },
}

/// The encoder's end of a link's [`LinkBuffers`].
pub struct BufferTap(Sender<(u64, BufferNotice)>);

impl BufferTap {
    /// Tells the link of the live buffer `frame`, as `event` goes out, carries, or of the
    /// call `event` settles.
    pub(super) fn tell(&self, event: &SequencedEnvelope, frame: &WireFrame) {
        let notice = match (
            carried(&event.envelope.event),
            carried_wire(&frame.envelope.event),
        ) {
            (AgentEvent::LiveToolBuf { id, body }, WireEvent::LiveToolBuf { buffer, .. }) => {
                BufferNotice::Published {
                    call_id: id.clone(),
                    feed: BufferFeed::resume(Arc::clone(body), buffer),
                }
            }
            (event, _) => match settled_call(event) {
                Some(call_id) => BufferNotice::Settled {
                    call_id: call_id.to_owned(),
                },
                None => return,
            },
        };
        let _ = self.0.send((event.sequence, notice));
    }

    /// Tells the link of each running buffer `sent`, the projection of `snapshot` that goes out,
    /// carries, as the host still holds it.
    pub(super) fn tell_snapshot(&self, snapshot: &SessionSnapshot, sent: &WireSessionSnapshot) {
        for (call_id, projected) in sent.state.running_buffers.iter().filter_map(carried_buffer) {
            let Some(buffer) = snapshot
                .state
                .running_buffers
                .0
                .iter()
                .filter_map(|running| running.buffer.upgrade())
                .find(|buffer| buffer.id() == projected.buffer_id)
            else {
                continue;
            };
            let notice = BufferNotice::Carried {
                call_id: call_id.to_owned(),
                feed: BufferFeed::resume(buffer, projected),
            };
            let _ = self.0.send((snapshot.sequence, notice));
        }
    }
}

/// The live buffers a link sent, by id, while the host still holds each: the only buffers
/// whose actions the link may ask for.
#[derive(Clone, Default)]
pub struct SentBuffers(Arc<Mutex<HashMap<u64, Weak<SharedBuf>>>>);

impl SentBuffers {
    /// Whether the link was sent the buffer `buffer_id`, which the host still holds.
    pub fn holds(&self, buffer_id: u64) -> bool {
        self.sent()
            .get(&buffer_id)
            .is_some_and(|buffer| buffer.strong_count() > 0)
    }

    fn record(&self, buffer: &Arc<SharedBuf>) {
        let mut sent = self.sent();
        sent.retain(|_, buffer| buffer.strong_count() > 0);
        sent.insert(buffer.id(), Arc::downgrade(buffer));
    }

    fn sent(&self) -> MutexGuard<'_, HashMap<u64, Weak<SharedBuf>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The live buffers a link sent, each followed from what the link sent of it until the call
/// that writes it settles or the link lets go.
pub struct LinkBuffers {
    notices: Receiver<(u64, BufferNotice)>,
    /// The notices of events the link has yet to write, oldest first.
    unwritten: VecDeque<(u64, BufferNotice)>,
    followed: HashMap<u64, Followed>,
    sent: SentBuffers,
    wake: Sender<()>,
    wakes: Receiver<()>,
    next_round: Instant,
}

/// A buffer a link follows, watched until the link lets go of it.
struct Followed {
    call_id: String,
    feed: BufferFeed,
    observer: ObserverId,
}

impl Drop for Followed {
    fn drop(&mut self) {
        self.feed.buffer.unobserve(self.observer);
    }
}

impl LinkBuffers {
    /// A link's buffers, and the tap its encoder tells them through.
    pub fn new() -> (BufferTap, Self) {
        let (tap, notices) = flume::unbounded();
        let (wake, wakes) = flume::bounded(1);
        let buffers = Self {
            notices,
            unwritten: VecDeque::new(),
            followed: HashMap::new(),
            sent: SentBuffers::default(),
            wake,
            wakes,
            next_round: Instant::now(),
        };
        (BufferTap(tap), buffers)
    }

    /// The buffers the link sent, as it sends more.
    pub fn sent(&self) -> SentBuffers {
        self.sent.clone()
    }

    /// Takes the notices of the events up to `sequence`, which the link writes next, and
    /// answers the last updates of the buffers whose calls settled, which go out before it.
    pub fn writing(&mut self, sequence: u64) -> Vec<WireBufferUpdate> {
        let mut last = Vec::new();
        for notice in self.through(sequence) {
            match notice {
                BufferNotice::Published { call_id, feed }
                | BufferNotice::Carried { call_id, feed } => self.follow(call_id, feed),
                BufferNotice::Settled { call_id } => last.extend(self.release(&call_id)),
            }
        }
        last
    }

    /// Takes the notices of the events the snapshot at `sequence` the link just encoded stands
    /// in for. The link never writes those events, so it follows only the buffers the snapshot
    /// itself carries.
    pub fn snapshot_taken(&mut self, sequence: u64) {
        for notice in self.through(sequence) {
            match notice {
                BufferNotice::Published { .. } => {}
                BufferNotice::Carried { call_id, feed } => self.follow(call_id, feed),
                BufferNotice::Settled { call_id } => {
                    self.release(&call_id);
                }
            }
        }
    }

    /// The changes of the buffers the link follows since it last sent them, once a round is
    /// due. The link lets go of a buffer nothing but it holds any more, which cannot change.
    pub fn updates(&mut self) -> Vec<WireBufferUpdate> {
        let now = Instant::now();
        if now < self.next_round {
            return Vec::new();
        }
        let updates: Vec<_> = self
            .followed
            .values_mut()
            .filter_map(|followed| followed.feed.update())
            .collect();
        self.followed
            .retain(|_, followed| Arc::strong_count(&followed.feed.buffer) > 1);
        if !updates.is_empty() {
            self.next_round = now + BUFFER_UPDATE_INTERVAL;
        }
        updates
    }

    /// Waits until a buffer the link follows changed and a round is due.
    pub async fn changed(&self) {
        while !self.followed.values().any(|followed| followed.feed.moved()) {
            let _ = self.wakes.recv_async().await;
        }
        Timer::at(self.next_round).await;
    }

    /// The notices up to `sequence`, in the order they came. A snapshot's come after those of
    /// the events published once the link subscribed.
    fn through(&mut self, sequence: u64) -> Vec<BufferNotice> {
        self.unwritten.extend(self.notices.drain());
        let (due, later): (VecDeque<_>, _) = mem::take(&mut self.unwritten)
            .into_iter()
            .partition(|(at, _)| *at <= sequence);
        self.unwritten = later;
        due.into_iter().map(|(_, notice)| notice).collect()
    }

    fn follow(&mut self, call_id: String, feed: BufferFeed) {
        self.sent.record(&feed.buffer);
        let wake = self.wake.clone();
        let observer = feed.buffer.observe(move || {
            let _ = wake.try_send(());
        });
        self.followed.insert(
            feed.buffer.id(),
            Followed {
                call_id,
                feed,
                observer,
            },
        );
    }

    fn release(&mut self, call_id: &str) -> Vec<WireBufferUpdate> {
        self.followed
            .extract_if(|_, followed| followed.call_id == call_id)
            .filter_map(|(_, mut followed)| followed.feed.update())
            .collect()
    }
}

/// The live buffers a front end copied from its host by the host's ids, each held and kept
/// current by the host's updates until the call that writes it settles, as the host's call holds
/// its own.
#[derive(Default)]
pub(super) struct CopiedBuffers {
    copies: HashMap<u64, (String, Arc<SharedBuf>)>,
    host: Option<Arc<dyn BufferHost>>,
}

impl CopiedBuffers {
    /// Sends the actions of every buffer the front end holds a copy of, and of every one it
    /// copies from now on, to `host`.
    pub(super) fn serve(&mut self, host: Arc<dyn BufferHost>) {
        for (_, copy) in self.copies.values() {
            serve_click(copy, &host);
        }
        self.host = Some(host);
    }

    /// Follows the buffer `event` carries, or lets go of the ones of the call it settles.
    pub(super) fn follow(&mut self, event: &AgentEvent) {
        let AgentEvent::LiveToolBuf { id, body } = carried(event) else {
            if let Some(call_id) = settled_call(event) {
                self.copies.retain(|_, (call, _)| call != call_id);
            }
            return;
        };
        if let Some(host) = &self.host {
            serve_click(body, host);
        }
        self.copies
            .insert(body.id(), (id.clone(), Arc::clone(body)));
    }

    /// Applies `update` to the copy of the buffer it names, while the front end holds one.
    pub(super) fn apply(&self, update: WireBufferUpdate) -> Result<(), NativeError> {
        let Some((_, copy)) = self.copies.get(&update.buffer_id) else {
            return Ok(());
        };
        match update.change {
            WireBufferChange::Append { lines } => {
                copy.extend(Vec::<SnapshotLine>::from_wire(lines)?);
            }
            WireBufferChange::Replace { lines } => copy.set_lines(FromWire::from_wire(lines)?),
        }
        Ok(())
    }
}

/// Has `host` run the click of `copy`, when it offers its host's.
fn serve_click(copy: &SharedBuf, host: &Arc<dyn BufferHost>) {
    if let Some(click) = copy.click()
        && let Ok(remote) = click.downcast::<RemoteClick>()
    {
        remote.serve(Arc::clone(host));
    }
}

/// `event`, or the event a side question's step carries.
pub(crate) fn carried(event: &AgentEvent) -> &AgentEvent {
    match event {
        AgentEvent::AsideStep(step) => match &step.step {
            AsideStepKind::Event(event) => event,
            _ => event,
        },
        _ => event,
    }
}

fn carried_wire(event: &WireEvent) -> &WireEvent {
    match event {
        WireEvent::AsideStep(step) => match &step.step {
            WireAsideStepKind::Event(event) => event,
            _ => event,
        },
        _ => event,
    }
}

/// The call `event` settles, itself or through a side question's step.
fn settled_call(event: &AgentEvent) -> Option<&str> {
    match carried(event) {
        AgentEvent::ToolDone(done) => Some(&done.id),
        AgentEvent::ToolAbandoned { id, .. } => Some(id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use caudra_storage::tool_calls::AbandonReason;
    use smol::future;
    use test_case::test_case;

    use super::*;
    use crate::agent::aside::AsideStep;
    use crate::native::event::tests::envelope;
    use crate::session::SessionEvents;
    use crate::types::{SnapshotSpan, SpanStyle};

    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const THIRD: &str = "third";
    const REPLACED: &str = "replaced";
    const CALL: &str = "call-1";
    const PUBLISHED_AT: u64 = 5;
    const SETTLED_AT: u64 = 6;
    const LATER_AT: u64 = 7;
    const CLICKED_ROW: usize = 3;
    const STREAMED_EARLY: &str =
        "a link must send no change of a buffer before the event carrying it";
    const NEVER_STREAMED: &str = "a link must send what a buffer gained after its event went out";
    const LAST_LINES_LOST: &str = "a settled call's last lines must go out ahead of its settling";
    const KEPT_FOLLOWING: &str = "a link must let go of a buffer once its call settled";
    const FOLLOWED_UNSENT: &str = "a link must never follow a buffer whose event it never wrote";
    const NOT_COALESCED: &str = "the changes between two rounds must go out as one update";
    const COPY_STALE: &str = "a copy must take every change its host sent of the buffer";
    const CLICKED_LOCALLY: &str = "a copied click must ask the host that serves the copy";
    const UNSENT_CLICKABLE: &str = "a link must never answer for a buffer it was not sent";
    const SENT_UNCLICKABLE: &str = "a link must answer for a live buffer it sent";
    const RELEASED_KEPT: &str = "a link must forget a buffer the host let go of";
    const CARRIED_UNCLICKABLE: &str =
        "a link must answer for a running buffer its snapshot carried";
    const CARRIED_UNSTREAMED: &str = "a link must stream a running buffer its snapshot carried";

    fn live(buffer: &Arc<SharedBuf>) -> AgentEvent {
        AgentEvent::LiveToolBuf {
            id: CALL.to_owned(),
            body: Arc::clone(buffer),
        }
    }

    fn aside(event: AgentEvent) -> AgentEvent {
        AgentEvent::AsideStep(AsideStep {
            aside_id: 1,
            thread_id: 1,
            task_id: None,
            clarifying: false,
            step: AsideStepKind::Event(Box::new(event)),
        })
    }

    fn abandoned() -> AgentEvent {
        AgentEvent::ToolAbandoned {
            id: CALL.to_owned(),
            reason: AbandonReason::TurnEnded,
            finished: false,
        }
    }

    fn tell(tap: &BufferTap, sequence: u64, event: AgentEvent) {
        let event = SequencedEnvelope {
            sequence,
            epoch: 0,
            envelope: Arc::new(envelope(event)),
        };
        tap.tell(&event, &WireFrame::from(&event));
    }

    /// A link following `buffer`, which the event at [`PUBLISHED_AT`] carried as `carry` wraps it.
    fn following(
        buffer: &Arc<SharedBuf>,
        carry: fn(AgentEvent) -> AgentEvent,
    ) -> (BufferTap, LinkBuffers) {
        let (tap, mut link) = LinkBuffers::new();
        tell(&tap, PUBLISHED_AT, carry(live(buffer)));
        assert!(link.writing(PUBLISHED_AT).is_empty());
        (tap, link)
    }

    fn line(text: &str) -> SnapshotLine {
        SnapshotLine {
            spans: vec![SnapshotSpan {
                text: text.to_owned(),
                style: SpanStyle::Default,
            }],
        }
    }

    fn texts(lines: &[WireSnapshotLine]) -> Vec<&str> {
        lines
            .iter()
            .map(|line| line.spans[0].text.as_str())
            .collect()
    }

    fn appended(update: Option<WireBufferUpdate>) -> Vec<String> {
        match update.expect("the buffer moved").change {
            WireBufferChange::Append { lines } => {
                texts(&lines).into_iter().map(str::to_owned).collect()
            }
            WireBufferChange::Replace { .. } => panic!("an append went out as a replace"),
        }
    }

    #[test]
    fn a_feed_sends_appends_then_a_replacement() {
        let buffer = Arc::new(SharedBuf::new());
        buffer.append(line(FIRST));
        let projected = buffer.project();
        let mut feed = BufferFeed::resume(Arc::clone(&buffer), &projected);
        assert!(feed.update().is_none());

        buffer.append(line(SECOND));
        assert_eq!(appended(feed.update()), [SECOND]);
        assert!(feed.update().is_none());

        buffer.set_lines(vec![line(REPLACED)]);
        let update = feed.update().expect("the buffer moved");
        assert_eq!(update.buffer_id, projected.buffer_id);
        assert_eq!(update.revision, buffer.state().revision);
        assert!(matches!(
            update.change,
            WireBufferChange::Replace { ref lines } if texts(lines) == [REPLACED]
        ));
    }

    #[test]
    fn a_feed_resumed_after_the_buffer_moved_replaces_the_lines() {
        let buffer = Arc::new(SharedBuf::new());
        let projected = buffer.project();
        buffer.append(line(FIRST));
        let mut feed = BufferFeed::resume(Arc::clone(&buffer), &projected);
        let update = feed.update().expect("the buffer moved");
        assert!(matches!(
            update.change,
            WireBufferChange::Replace { ref lines } if texts(lines) == [FIRST]
        ));
    }

    /// A host's feed watches the buffer beside the local front end's own
    /// watcher, and both see every append.
    #[test]
    fn a_feed_and_a_local_watcher_both_follow_the_buffer() {
        let buffer = Arc::new(SharedBuf::new());
        let local = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&local);
        buffer.observe(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let (woken, wakes) = flume::unbounded();
        buffer.observe(move || {
            let _ = woken.send(());
        });
        let mut feed = BufferFeed::resume(Arc::clone(&buffer), &buffer.project());

        buffer.append(line(FIRST));
        buffer.append(line(SECOND));
        assert_eq!(wakes.drain().count(), 2);
        assert_eq!(local.load(Ordering::SeqCst), 2);
        assert_eq!(appended(feed.update()), [FIRST, SECOND]);
    }

    #[test]
    fn a_clickable_buffer_offers_its_click() {
        let buffer = SharedBuf::new();
        assert!(buffer.project().actions.is_empty());
        buffer.set_click(Arc::new(()));
        assert_eq!(buffer.project().actions, [BUFFER_CLICK_ACTION]);
    }

    /// A front end's copy keeps the host's id, so a click it sends back names the host's
    /// buffer, and offers the host's click without running anything itself.
    #[test]
    fn a_reversed_buffer_is_the_hosts_by_id_and_click() {
        let buffer = SharedBuf::new();
        buffer.append(line(FIRST));
        let plain = SharedBuf::from_wire(buffer.project()).expect("a buffer reverses");
        assert!(plain.click().is_none());

        buffer.set_click(Arc::new(()));
        let sent = buffer.project();
        let copy = SharedBuf::from_wire(sent.clone()).expect("a buffer reverses");
        assert_eq!(copy.id(), buffer.id());
        assert!(copy.click().is_some_and(|click| click.is::<RemoteClick>()));
        assert_eq!(
            serde_json::to_value(copy.project()).expect("a buffer serializes"),
            serde_json::to_value(sent).expect("a buffer serializes"),
        );
    }

    #[test_case(|event| event ; "carried_by_its_event")]
    #[test_case(aside ; "carried_by_a_side_question")]
    fn a_link_sends_what_a_buffer_gained_once_its_event_went_out(
        carry: fn(AgentEvent) -> AgentEvent,
    ) {
        let buffer = Arc::new(SharedBuf::new());
        buffer.append(line(FIRST));
        let (tap, mut link) = LinkBuffers::new();
        tell(&tap, PUBLISHED_AT, carry(live(&buffer)));
        buffer.append(line(SECOND));
        assert!(link.updates().is_empty(), "{STREAMED_EARLY}");

        assert!(link.writing(PUBLISHED_AT).is_empty());
        let updates = link.updates();

        assert_eq!(updates.len(), 1, "{NEVER_STREAMED}");
        assert_eq!(updates[0].buffer_id, buffer.id());
        assert_eq!(
            appended(updates.into_iter().next()),
            [SECOND],
            "{NEVER_STREAMED}"
        );
    }

    #[test_case(abandoned() ; "abandoned")]
    #[test_case(aside(abandoned()) ; "abandoned_in_a_side_question")]
    fn a_settled_call_sends_its_last_lines_ahead_and_is_let_go(settled: AgentEvent) {
        let buffer = Arc::new(SharedBuf::new());
        let (tap, mut link) = following(&buffer, |event| event);
        buffer.append(line(FIRST));
        tell(&tap, SETTLED_AT, settled);

        let last = link.writing(SETTLED_AT);
        buffer.append(line(SECOND));

        assert_eq!(
            appended(last.into_iter().next()),
            [FIRST],
            "{LAST_LINES_LOST}"
        );
        assert!(link.updates().is_empty(), "{KEPT_FOLLOWING}");
        assert!(link.followed.is_empty(), "{KEPT_FOLLOWING}");
    }

    #[test]
    fn a_buffer_a_snapshot_stood_in_for_is_never_followed() {
        let buffer = Arc::new(SharedBuf::new());
        let (tap, mut link) = LinkBuffers::new();
        tell(&tap, PUBLISHED_AT, live(&buffer));

        link.snapshot_taken(PUBLISHED_AT);
        buffer.append(line(FIRST));

        assert!(link.updates().is_empty(), "{FOLLOWED_UNSENT}");
        assert!(link.followed.is_empty(), "{FOLLOWED_UNSENT}");
    }

    /// R-CBUFFERCAP: a link answers for the buffers whose events it wrote while the host holds
    /// them, never for one a snapshot stood in for, and forgets the ones the host let go of.
    #[test]
    fn a_link_answers_only_for_the_live_buffers_it_sent() {
        let stood_in = Arc::new(SharedBuf::new());
        let sent = Arc::new(SharedBuf::new());
        let later = Arc::new(SharedBuf::new());
        let (tap, mut link) = LinkBuffers::new();
        let buffers = link.sent();
        tell(&tap, PUBLISHED_AT, live(&stood_in));
        link.snapshot_taken(PUBLISHED_AT);
        tell(&tap, SETTLED_AT, live(&sent));
        link.writing(SETTLED_AT);
        let sent_id = sent.id();

        assert!(!buffers.holds(stood_in.id()), "{UNSENT_CLICKABLE}");
        assert!(buffers.holds(sent_id), "{SENT_UNCLICKABLE}");
        drop(sent);
        link.updates();
        assert!(!buffers.holds(sent_id), "{RELEASED_KEPT}");
        tell(&tap, LATER_AT, live(&later));
        link.writing(LATER_AT);
        assert_eq!(
            buffers.sent().keys().copied().collect::<Vec<_>>(),
            [later.id()],
            "{RELEASED_KEPT}"
        );
    }

    /// FU-ATTACHBUFFERS: a link follows each running buffer the snapshot it encoded carries,
    /// and answers for it, though the events published once it subscribed told it of theirs
    /// first.
    #[test]
    fn a_link_follows_the_running_buffers_its_snapshot_carried() {
        let buffer = Arc::new(SharedBuf::new());
        let hub = SessionEvents::new(SessionSnapshot::default());
        hub.publish(envelope(live(&buffer))).unwrap();
        let snapshot = hub.snapshot();
        let (tap, mut link) = LinkBuffers::new();
        tell(&tap, snapshot.sequence + 1, abandoned());

        tap.tell_snapshot(&snapshot, &snapshot.project());
        link.snapshot_taken(snapshot.sequence);
        buffer.append(line(FIRST));

        assert!(link.sent().holds(buffer.id()), "{CARRIED_UNCLICKABLE}");
        assert_eq!(
            appended(link.updates().into_iter().next()),
            [FIRST],
            "{CARRIED_UNSTREAMED}"
        );
    }

    #[test]
    fn the_changes_between_rounds_go_out_as_one_update() {
        let buffer = Arc::new(SharedBuf::new());
        let (_tap, mut link) = following(&buffer, |event| event);
        assert!(future::block_on(future::poll_once(link.changed())).is_none());

        buffer.append(line(SECOND));
        buffer.append(line(THIRD));
        future::block_on(link.changed());

        assert_eq!(
            appended(link.updates().into_iter().next()),
            [SECOND, THIRD],
            "{NOT_COALESCED}"
        );
    }

    #[test]
    fn a_link_lets_go_of_a_buffer_nothing_else_holds() {
        let buffer = Arc::new(SharedBuf::new());
        let (_tap, mut link) = following(&buffer, |event| event);
        drop(buffer);

        assert!(link.updates().is_empty());
        assert!(link.followed.is_empty(), "{KEPT_FOLLOWING}");
    }

    #[test]
    fn a_copy_takes_what_its_host_sent_until_the_call_settles() {
        let host = Arc::new(SharedBuf::new());
        host.append(line(FIRST));
        let copy = Arc::new(SharedBuf::from_wire(host.project()).expect("a buffer reverses"));
        let mut copies = CopiedBuffers::default();
        copies.follow(&live(&copy));
        let mut feed = BufferFeed::resume(Arc::clone(&host), &host.project());

        host.append(line(SECOND));
        copies
            .apply(feed.update().expect("the buffer moved"))
            .expect("an update applies");
        let grown = copy.state().lines.len();
        host.set_lines(vec![line(REPLACED)]);
        copies
            .apply(feed.update().expect("the buffer moved"))
            .expect("an update applies");
        let replaced = copy.state().lines.clone();
        copies.follow(&abandoned());
        host.append(line(THIRD));
        copies
            .apply(feed.update().expect("the buffer moved"))
            .expect("an update applies");

        assert_eq!(grown, 2, "{COPY_STALE}");
        assert_eq!(*replaced, [line(REPLACED)], "{COPY_STALE}");
        assert_eq!(copy.state().lines, replaced, "{KEPT_FOLLOWING}");
    }

    #[derive(Default)]
    struct Asked(Mutex<Vec<(u64, String, usize)>>);

    impl BufferHost for Asked {
        fn act(&self, buffer_id: u64, action: &str, row: usize) {
            self.0
                .lock()
                .unwrap()
                .push((buffer_id, action.to_owned(), row));
        }
    }

    #[test]
    fn a_copied_click_asks_the_host_that_serves_the_copy() {
        let host = SharedBuf::new();
        host.set_click(Arc::new(()));
        let copy = Arc::new(SharedBuf::from_wire(host.project()).expect("a buffer reverses"));
        let click = copy
            .click()
            .and_then(|click| click.downcast::<RemoteClick>().ok())
            .expect("a copy offers the host's click");
        assert!(!click.click(CLICKED_ROW), "{CLICKED_LOCALLY}");
        let asked = Arc::new(Asked::default());
        let mut copies = CopiedBuffers::default();
        copies.serve(Arc::clone(&asked) as Arc<dyn BufferHost>);

        copies.follow(&live(&copy));

        assert!(click.click(CLICKED_ROW), "{CLICKED_LOCALLY}");
        assert_eq!(
            *asked.0.lock().unwrap(),
            [(host.id(), BUFFER_CLICK_ACTION.to_owned(), CLICKED_ROW)],
            "{CLICKED_LOCALLY}"
        );
    }
}
