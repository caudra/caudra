//! The client half of a native channel: what a front end opens a session its host runs
//! through, as a tab's [`NativeAttachment`]. It installs the host's snapshot, reads what the
//! host held for the link, and keeps the session's copy current from every frame after it.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use caudra_agent::native::{
    Asked, BufferHost, CopiedQueue, HeldReader, HostId, MirrorError, SessionCopy, StandIns,
    TabReportChannels, WireTabReport, WireTabReportFrame, WireTranscriptChunk, WireTranscriptRef,
    WireValueChunk, WireValueRef, read_frame, write_frame,
};
use caudra_agent::restart::RestoredInterruption;
use caudra_agent::session::control::ControlError;
use caudra_agent::{CancelMap, QueueItemId};
use flume::{Receiver, Sender};
use smol::future;
use smol::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use super::channel::{ReplyParts, WireChannelFrame};
use super::peer::HostPeer;
use super::proxy::{RemoteControl, queue_operation};
use super::rpc::{
    OperationId, WireChunk, WireControlError, WireOperation, WireOutcome, WireQueueOutcome,
    WireRead, WireReply, WireRequest, WireResult,
};
use super::tasks::HostTasks;
use crate::locked;
use crate::owner::{AttachedSession, NativeAttachment, NativeReads};
use crate::server::TabParams;

const NO_SNAPSHOT: &str = "the host ended the channel before it sent the session's snapshot";
const NOT_A_SNAPSHOT: &str = "the host's first frame was not the session's snapshot";
const NO_SESSION: &str = "the host's snapshot named no session";
const NO_MODEL: &str = "a remote tab shows its own model, and this tab named none";
const NO_PERMISSIONS: &str =
    "a remote tab asks through its own permissions, and this tab named none";
const NEVER_QUEUED: &str = "the host never queued the prompt this names";

/// A chunk of what the host held, once read.
type Held<T> = Pin<Box<dyn Future<Output = Option<T>> + Send>>;

/// The ids a front end's operations take on one host, which never repeat across the channels
/// it opens there, as the host refuses an id its controller used already.
#[derive(Default)]
pub struct OperationIds(AtomicU64);

impl OperationIds {
    fn next(&self) -> OperationId {
        OperationId(self.0.fetch_add(1, Ordering::Relaxed) + 1)
    }
}

/// A frame the host sent besides a reply.
enum Downstream {
    Snapshot(Vec<u8>),
    Frame(Vec<u8>),
    Report(Box<WireTabReportFrame>),
    Goal(Vec<u8>),
    Tasks(Vec<u8>),
    Automations(Vec<u8>),
    /// A queue listing, numbered as the channel read it among the others.
    Queue(u64, Vec<u8>),
    Transcript(WireTranscriptRef),
    Buffer(Vec<u8>),
    Mcp(Vec<u8>),
    Peer(Vec<u8>),
}

/// The client's end of the channel while it is open, `None` once it ended.
pub(super) struct Requests {
    open: Mutex<Option<OpenRequests>>,
    ids: Arc<OperationIds>,
}

/// The requests an open channel writes, and who waits on each reply.
struct OpenRequests {
    outgoing: Sender<WireRequest>,
    waiting: HashMap<OperationId, Sender<WireResult>>,
    /// The requests that name a prompt the tab queued, which go out under the id the host
    /// gives it.
    naming: HashMap<OperationId, HostId>,
}

/// Ends the channel's requests once whatever reads its replies stops, however it stops.
struct EndsRequests(Arc<Requests>);

impl Drop for EndsRequests {
    fn drop(&mut self) {
        self.0.ended();
    }
}

/// A request handed to the channel, whose reply is still to come.
pub(super) struct Asking {
    op: OperationId,
    replied: Receiver<WireResult>,
}

impl Requests {
    fn open(outgoing: Sender<WireRequest>, ids: Arc<OperationIds>) -> Self {
        Self {
            open: Mutex::new(Some(OpenRequests {
                outgoing,
                waiting: HashMap::new(),
                naming: HashMap::new(),
            })),
            ids,
        }
    }

    /// Hands `operation` to the channel in the order asked. Refused as closed once the channel
    /// ended, as it was never sent.
    pub(super) fn submit(&self, operation: WireOperation) -> Result<Asking, ControlError> {
        self.submit_naming(operation, None)
    }

    /// Hands `operation` to the channel as [`Self::submit`] does, the prompt it names going out
    /// under the id `naming` settles on.
    fn submit_naming(
        &self,
        operation: WireOperation,
        naming: Option<HostId>,
    ) -> Result<Asking, ControlError> {
        let op = self.ids.next();
        let (reply, replied) = flume::bounded(1);
        let mut open = locked(&self.open);
        let open = open.as_mut().ok_or(ControlError::Closed)?;
        if let Some(naming) = naming {
            open.naming.insert(op, naming);
        }
        if open.outgoing.send(WireRequest { op, operation }).is_err() {
            open.naming.remove(&op);
            return Err(ControlError::Closed);
        }
        open.waiting.insert(op, reply);
        Ok(Asking { op, replied })
    }

    fn naming(&self, op: OperationId) -> Option<HostId> {
        locked(&self.open)
            .as_mut()
            .and_then(|open| open.naming.remove(&op))
    }

    async fn read(&self, read: WireRead) -> Option<WireChunk> {
        match self
            .submit(WireOperation::Read { read })
            .ok()?
            .outcome()
            .await
        {
            Ok(WireOutcome::Chunk { chunk }) => chunk,
            _ => None,
        }
    }

    fn replied(&self, op: OperationId, result: WireResult) {
        if let Some(reply) = locked(&self.open)
            .as_mut()
            .and_then(|open| open.waiting.remove(&op))
        {
            let _ = reply.send(result);
        }
    }

    /// Ends every wait, as nobody hears a reply from now on, and lets the writer end the
    /// channel.
    fn ended(&self) {
        locked(&self.open).take();
    }
}

impl Asking {
    /// What the host answered. A channel that ended first leaves the outcome unknown, and
    /// nothing sends the request again.
    pub(super) async fn outcome(self) -> Result<WireOutcome, ControlError> {
        match self.replied.recv_async().await {
            Ok(result) => result.map_err(Into::into),
            Err(_) => Err(ControlError::OutcomeUnknown { op: self.op.0 }),
        }
    }
}

pub(super) struct Reader(pub(super) Arc<Requests>);

impl HeldReader for Reader {
    fn value(&self, reference: WireValueRef, start: usize) -> Held<WireValueChunk> {
        let requests = Arc::clone(&self.0);
        Box::pin(async move {
            match requests.read(WireRead::Value { reference, start }).await? {
                WireChunk::Value(chunk) => Some(chunk),
                WireChunk::Transcript(_) => None,
            }
        })
    }

    fn transcript(&self, reference: WireTranscriptRef, start: usize) -> Held<WireTranscriptChunk> {
        let requests = Arc::clone(&self.0);
        Box::pin(async move {
            match requests
                .read(WireRead::Transcript { reference, start })
                .await?
            {
                WireChunk::Transcript(chunk) => Some(chunk),
                WireChunk::Value(_) => None,
            }
        })
    }
}

/// Opens the session the host serves over `input` and `output` as `tab`'s, which shows the
/// tab's model and asks through its permissions. Every operation takes its id from `ids`.
/// Closing the attachment's session lets go of the channel.
pub async fn attach(
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin + Send + 'static,
    tab: &TabParams,
    ids: Arc<OperationIds>,
) -> Result<NativeAttachment, String> {
    let model_slot = tab.runtime.model.clone().ok_or(NO_MODEL)?;
    let permissions = tab.runtime.permissions.clone().ok_or(NO_PERMISSIONS)?;
    let (outgoing, requests) = flume::unbounded();
    let (frames, downstream) = flume::unbounded();
    let requests_out = Arc::new(Requests::open(outgoing, ids));
    let writing = smol::spawn(write_requests(
        output,
        requests,
        Arc::downgrade(&requests_out),
    ));
    let listings = CopiedQueue::default();
    let reading = smol::spawn(read_frames(
        input,
        frames,
        EndsRequests(Arc::clone(&requests_out)),
        listings.clone(),
    ));
    let asking = Arc::clone(&requests_out);
    let reader = Reader(requests_out);
    let snapshot = match downstream.recv_async().await {
        Ok(Downstream::Snapshot(snapshot)) => snapshot,
        Ok(
            Downstream::Frame(_)
            | Downstream::Report(_)
            | Downstream::Goal(_)
            | Downstream::Tasks(_)
            | Downstream::Automations(_)
            | Downstream::Queue(..)
            | Downstream::Transcript(_)
            | Downstream::Buffer(_)
            | Downstream::Mcp(_)
            | Downstream::Peer(_),
        ) => {
            return Err(NOT_A_SNAPSHOT.into());
        }
        Err(_) => return Err(NO_SNAPSHOT.into()),
    };
    let path_locks = tab.runtime.path_locks.clone().unwrap_or_default();
    let mut copy = SessionCopy::open(&snapshot, &reader, model_slot, path_locks)
        .await
        .map_err(|error| error.to_string())?;
    let tab_reports = TabReportChannels::of(
        &tab.runtime,
        Arc::clone(&copy.shares().stop_latch),
        Arc::clone(&copy.shares().revert_pending),
        RestoredInterruption::default(),
    );
    let reconciled = copy.tab().reconcile.clone().map(WireTabReport::Reconcile);
    let offer = WireTabReport::ResumeOffer(copy.tab().resume_offer);
    for report in reconciled.into_iter().chain([offer]) {
        tab_reports
            .deliver(report)
            .map_err(|error| error.to_string())?;
    }
    tab_reports
        .restore_run(&copy.events().snapshot(), copy.tab())
        .map_err(|error| error.to_string())?;
    let events = copy.events().subscribe_envelopes();
    let session_id = events.snapshot.session_id.ok_or(NO_SESSION)?;
    let host_tasks = Arc::new(HostTasks::new(Arc::clone(&asking)));
    copy.copy_reopened(|task_id| host_tasks.interrupted_transcript(task_id))
        .await
        .map_err(|error| error.to_string())?;
    copy.serve_tasks(session_id, host_tasks);
    copy.serve_buffers(Arc::new(HostBuffers(Arc::downgrade(&asking))));
    copy.serve_peer(Arc::new(HostPeer(Arc::clone(&asking))));
    copy.copy_queue(listings.clone());
    let StandIns {
        queue,
        btw_prompt,
        tools_preview,
        runtimes,
        resources,
        copied,
    } = copy.stand_ins(session_id);
    let control = RemoteControl::new(
        asking,
        copy.events().clone(),
        listings.clone(),
        Arc::clone(&copy.shares().model_slot),
        tab.runtime.vacate_hook.clone(),
    );
    let reads = NativeReads {
        events: copy.events().clone(),
        queue,
        cancels: Arc::default(),
        subagent_cancels: Arc::new(CancelMap::new()),
        answers: Arc::clone(&resources.load().answers),
        permissions,
        goal: copied.goal.clone(),
        autopilot: Some(copied.autopilot.clone()),
        context: Default::default(),
        btw_prompt,
        tools_preview,
        background: None,
        workflow: None,
        runtimes,
        automation_events: Default::default(),
        mcp: Default::default(),
        restored: tab_reports.restored.clone(),
        resources,
        shares: copy.shares().clone(),
        intents: None,
        tab_reports: tab_reports.clone(),
        copied: Some(copied),
        task_guidance: None,
    };
    let following = smol::spawn(follow(copy, downstream, reader, tab_reports, listings));
    Ok(NativeAttachment {
        control: Arc::new(control),
        events,
        reads,
        session: Some(AttachedSession::channel([reading, following], writing)),
    })
}

/// Asks the host to run the actions of the live buffers a remote tab copied from it (S3).
struct HostBuffers(Weak<Requests>);

impl BufferHost for HostBuffers {
    fn act(&self, buffer_id: u64, action: &str, row: usize) {
        let Some(requests) = self.0.upgrade() else {
            return;
        };
        let asked = requests.submit(WireOperation::BufferAction {
            buffer_id,
            action: action.to_owned(),
            row,
        });
        smol::spawn(async move {
            let outcome = match asked {
                Ok(asking) => asking.outcome().await,
                Err(error) => Err(error),
            };
            if let Err(error) = outcome {
                tracing::debug!(buffer_id, %error, "the host did not run a buffer action");
            }
        })
        .detach();
    }
}

/// Writes each request until nobody can ask any more, then ends the channel, which the host
/// hears as the client letting go. A request naming a prompt the tab queued waits for the
/// host's id for it, and every request behind it waits too, so the host takes each up in the
/// order asked.
async fn write_requests(
    mut output: impl AsyncWrite + Unpin,
    requests: Receiver<WireRequest>,
    asking: Weak<Requests>,
) {
    while let Ok(mut request) = requests.recv_async().await {
        if !name_host_prompt(&asking, &mut request).await {
            continue;
        }
        if let Err(error) = write_frame(&mut output, &request).await {
            tracing::debug!(%error, "a native channel stopped taking requests");
            return;
        }
    }
    let _ = output.close().await;
}

/// Puts the host's id for the prompt the tab queued that `request` names in place of the tab's
/// own, once the host gave it one, and answers whether to send it. A request naming a prompt
/// the host never queued is refused here and never sent.
async fn name_host_prompt(asking: &Weak<Requests>, request: &mut WireRequest) -> bool {
    let Some(naming) = asking
        .upgrade()
        .and_then(|asking| asking.naming(request.op))
    else {
        return true;
    };
    if let (Some(host_id), Some(named)) = (naming.get().await, named_item(&mut request.operation)) {
        *named = host_id;
        return true;
    }
    if let Some(asking) = asking.upgrade() {
        let message = NEVER_QUEUED.to_owned();
        asking.replied(request.op, Err(WireControlError::Refused { message }));
    }
    false
}

/// Hands each reply to whoever waits on it and every other frame to `frames`, until the host
/// ends the channel or the tab stops reading. Whoever still waits then hears it ended, and
/// nobody asks anything more.
async fn read_frames(
    mut input: impl AsyncRead + Unpin,
    frames: Sender<Downstream>,
    requests: EndsRequests,
    queue: CopiedQueue,
) {
    let mut parts = ReplyParts::default();
    let answer = |reply: WireReply| {
        queue.replied(reply.op.0, admitted(&reply.result));
        requests.0.replied(reply.op, reply.result);
    };
    loop {
        let downstream = match read_frame::<WireChannelFrame>(&mut input).await {
            Ok(Some(WireChannelFrame::Reply(reply))) => {
                answer(reply);
                continue;
            }
            Ok(Some(WireChannelFrame::ReplyPart(part))) => match parts.join(part) {
                Ok(joined) => {
                    if let Some(reply) = joined {
                        answer(reply);
                    }
                    continue;
                }
                Err(error) => {
                    tracing::debug!(%error, "a native host sent a reply the client cannot read");
                    break;
                }
            },
            Ok(Some(WireChannelFrame::Queue(frame))) => {
                Downstream::Queue(queue.read_listing(), frame.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Snapshot(snapshot))) => {
                Downstream::Snapshot(snapshot.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Frame(frame))) => {
                Downstream::Frame(frame.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Report(frame))) => Downstream::Report(Box::new(frame)),
            Ok(Some(WireChannelFrame::Goal(frame))) => {
                Downstream::Goal(frame.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Tasks(frame))) => {
                Downstream::Tasks(frame.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Automations(frame))) => {
                Downstream::Automations(frame.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Transcript(reference))) => Downstream::Transcript(reference),
            Ok(Some(WireChannelFrame::Buffer(frame))) => {
                Downstream::Buffer(frame.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Mcp(frame))) => {
                Downstream::Mcp(frame.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Peer(frame))) => {
                Downstream::Peer(frame.get().as_bytes().to_vec())
            }
            Ok(None) => break,
            Err(error) => {
                tracing::debug!(%error, "a native host sent a frame the client cannot read");
                break;
            }
        };
        if frames.send(downstream).is_err() {
            break;
        }
    }
    queue.ended();
}

/// Keeps `copy` current from every frame after its snapshot, and hands the tab each report the
/// host's runtime made to it. A frame it cannot take ends the copy, which a front end shows as
/// the session closing, never as a guess.
async fn follow(
    mut copy: SessionCopy,
    frames: Receiver<Downstream>,
    reader: Reader,
    tab_reports: TabReportChannels,
    queue: CopiedQueue,
) {
    enum Next {
        Frame(Downstream),
        Asked,
    }
    loop {
        let next = future::or(
            async { frames.recv_async().await.ok().map(Next::Frame) },
            async {
                loop {
                    let asked = queue.listen_asks();
                    if !queue.asks().is_empty() {
                        return Some(Next::Asked);
                    }
                    asked.await;
                }
            },
        )
        .await;
        let frame = match next {
            Some(Next::Frame(frame)) => frame,
            Some(Next::Asked) => {
                flush_asks(&queue, &reader.0);
                continue;
            }
            None => break,
        };
        let taken: Result<(), MirrorError> = match frame {
            Downstream::Snapshot(snapshot) => copy
                .resync(&snapshot, &reader, &tab_reports)
                .await
                .map_err(Into::into),
            Downstream::Frame(frame) => copy.take(&frame, &reader, &tab_reports).await,
            Downstream::Report(frame) => copy
                .report(*frame)
                .map_or(Ok(()), |report| tab_reports.deliver(report))
                .map_err(Into::into),
            Downstream::Goal(frame) => copy.goals(&frame, &reader).await.map_err(Into::into),
            Downstream::Tasks(frame) => copy.tasks(&frame, &reader).await.map_err(Into::into),
            Downstream::Automations(frame) => {
                copy.automations(&frame, &reader).await.map_err(Into::into)
            }
            Downstream::Queue(number, frame) => copy
                .queue(number, &frame, &reader)
                .await
                .map_err(Into::into),
            Downstream::Transcript(reference) => copy
                .transcript(reference, &reader)
                .await
                .map_err(Into::into),
            Downstream::Buffer(frame) => copy.buffer(&frame, &reader).await.map_err(Into::into),
            Downstream::Mcp(frame) => copy.mcp(&frame, &reader).await.map_err(Into::into),
            Downstream::Peer(frame) => copy.peer(&frame, &reader).await.map_err(Into::into),
        };
        if let Err(error) = taken {
            tracing::warn!(%error, "a remote session's copy took a frame it cannot follow, closing it");
            break;
        }
    }
    copy.events().close();
}

/// Asks the host what the tab asked of the queue it shows, and tells `queue` what it answered.
/// Asks the host everything `queue`'s tab asked and the channel has yet to, in the order asked.
pub(super) fn flush_asks(queue: &CopiedQueue, requests: &Requests) {
    queue.flush_asks(|asked| ask_host(queue, requests, asked));
}

fn ask_host(queue: &CopiedQueue, requests: &Requests, asked: Asked) {
    let Asked { token, ask, naming } = asked;
    let mut asking = None;
    let asked = queue.ask(token, || {
        let submitted = requests.submit_naming(queue_operation(ask), naming)?;
        let op = submitted.op.0;
        asking = Some(submitted);
        Ok::<_, ControlError>(op)
    });
    let Some(asking) = asking.filter(|_| asked.is_ok()) else {
        queue.answered(token, false);
        return;
    };
    let queue = queue.clone();
    smol::spawn(async move { queue.answered(token, applied(asking.outcome().await)) }).detach();
}

/// The id the host gave the prompt it answered for with `result`, if it queued one.
fn admitted(result: &WireResult) -> Option<QueueItemId> {
    match result {
        Ok(WireOutcome::QueueAdmission { outcome, .. }) => match outcome {
            WireQueueOutcome::Started { id, .. }
            | WireQueueOutcome::Queued { id, .. }
            | WireQueueOutcome::Steered { id, .. }
            | WireQueueOutcome::Replaced { id, .. } => Some(*id),
            WireQueueOutcome::Refused { .. } => None,
        },
        _ => None,
    }
}

/// The prompt a queue operation names.
fn named_item(operation: &mut WireOperation) -> Option<&mut QueueItemId> {
    match operation {
        WireOperation::QueueEdit { id, .. }
        | WireOperation::QueueBeginEdit { id, .. }
        | WireOperation::QueueFinishEdit { id, .. }
        | WireOperation::QueueCancelEdit { id, .. }
        | WireOperation::QueueMove { id, .. }
        | WireOperation::QueueRemove { id, .. }
        | WireOperation::QueueSetAdmission { id, .. }
        | WireOperation::QueueHold { id, .. }
        | WireOperation::QueueRelease { id, .. } => Some(id),
        _ => None,
    }
}

/// Whether the host did what a queue operation it answered with `outcome` asked.
fn applied(outcome: Result<WireOutcome, ControlError>) -> bool {
    match outcome {
        Ok(WireOutcome::Flag { value }) => value,
        Ok(WireOutcome::QueueRemoved { removed }) => removed.is_some(),
        Ok(WireOutcome::QueueDraft { draft }) => draft.is_some(),
        Ok(WireOutcome::QueueAdmission { outcome, .. }) => {
            !matches!(outcome, WireQueueOutcome::Refused { .. })
        }
        Ok(WireOutcome::Done) => true,
        Ok(_) | Err(_) => false,
    }
}

#[cfg(test)]
impl Requests {
    /// Requests nobody serves: each one sent lands in the receiver returned.
    pub(super) fn unserved() -> (Arc<Self>, Receiver<WireRequest>) {
        let (outgoing, sent) = flume::unbounded();
        (Arc::new(Self::open(outgoing, Arc::default())), sent)
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use caudra_agent::native::{BUFFER_CLICK_ACTION, QueueAsk};
    use caudra_agent::{AgentInput, AgentMode, PromptAdmission};
    use caudra_providers::ThinkingConfig;
    use test_case::test_case;

    use super::*;
    use crate::native::backlog::reply_bytes;
    use crate::native::channel::reply_frames;
    use crate::native::rpc::{WireDraft, WirePermissionAnswer};
    use caudra_agent::native::NATIVE_FRAME_BYTES;

    const RESENT: &str = "a request whose channel ended must never be sent again";
    const REQUEST_ID: &str = "request-1";
    const QUEUED: &str = "a prompt queued behind the run";
    const SENT_UNNAMED: &str =
        "a request naming a prompt the tab queued must go out under the host's id for it";
    const SENT_UNQUEUED: &str =
        "a request naming a prompt the host never queued must be answered and never go out";
    const CLICKED_BUFFER: u64 = 7;
    const CLICKED_ROW: usize = 3;
    const ACTION_UNSENT: &str = "a copied buffer's action must go to the host as a buffer action";
    const ESCAPED_LINE: &str = "a \"quoted\" line\n";
    const FRAMES_OVER: usize = 3;
    const UNFITTED: &str = "every frame of a reply must fit the frame cap";
    const UNJOINED: &str = "a reply sent in parts must reach its asker whole";

    fn permission_answer() -> WireOperation {
        WireOperation::PermissionAnswer {
            request_id: REQUEST_ID.into(),
            answer: WirePermissionAnswer::AllowAlwaysGlobal,
        }
    }

    #[test_case(WireOperation::Compact ; "compact")]
    #[test_case(WireOperation::CancelRun { run_id: Some(1) } ; "cancel_run")]
    #[test_case(WireOperation::Answer { request_id: REQUEST_ID.into(), payload: String::new() } ; "answer")]
    #[test_case(permission_answer() ; "permission_answer")]
    #[test_case(WireOperation::SwitchConversation { task_id: None, model: None, thinking: None } ; "switch_conversation")]
    fn a_request_the_channel_ended_under_has_an_unknown_outcome_and_is_never_resent(
        operation: WireOperation,
    ) {
        let (requests, sent) = Requests::unserved();
        let asking = requests.submit(operation.clone()).unwrap();
        let first = sent.try_recv().unwrap();

        requests.ended();
        let outcome = smol::block_on(smol::future::poll_once(asking.outcome()));
        let after = requests.submit(operation).err();

        assert!(
            matches!(outcome, Some(Err(ControlError::OutcomeUnknown { op })) if op == first.op.0),
            "{outcome:?}"
        );
        assert!(matches!(after, Some(ControlError::Closed)), "{after:?}");
        assert!(sent.try_recv().is_err(), "{RESENT}");
    }

    /// The tab queues a prompt it shows as `shown` and asks the host to remove it before the
    /// host answers, as Esc right after queueing does: the prompt's operation and the removal.
    fn removing_unanswered(
        requests: &Requests,
        sent: &Receiver<WireRequest>,
        queue: &CopiedQueue,
        shown: QueueItemId,
    ) -> (OperationId, WireRequest) {
        let input = AgentInput {
            paste_ranges: Vec::new(),
            message: QUEUED.into(),
            message_id: None,
            mode: AgentMode::Build,
            plan: None,
            images: Vec::new(),
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking: ThinkingConfig::Off,
            fast: false,
            prompt: None,
            resume: false,
        };
        queue.ask_host(QueueAsk::Submit {
            id: shown,
            input: Box::new(input),
            admission: PromptAdmission::Queue,
            displayed: false,
        });
        queue.ask_host(QueueAsk::Remove(shown));
        flush_asks(queue, requests);
        let submitted = sent.try_recv().unwrap().op;
        (submitted, sent.try_recv().unwrap())
    }

    /// Esc right after queueing removes a prompt the tab shows under its own id: the removal
    /// waits for the host's id and goes out under it, never under the tab's.
    #[test]
    fn a_removal_of_a_prompt_the_host_has_yet_to_queue_goes_out_under_the_hosts_id() {
        let (requests, sent) = Requests::unserved();
        let queue = CopiedQueue::default();
        let [shown, host] = [QueueItemId::new(), QueueItemId::new()];
        let (submitted, mut removal) = removing_unanswered(&requests, &sent, &queue, shown);
        let asking = Arc::downgrade(&requests);

        let (early, sends) = smol::block_on(async {
            let mut naming = pin!(name_host_prompt(&asking, &mut removal));
            let early = future::poll_once(&mut naming).await;
            queue.replied(submitted.0, Some(host));
            (early, naming.await)
        });

        assert_eq!(early, None, "{SENT_UNNAMED}");
        assert!(sends, "{SENT_UNNAMED}");
        assert!(
            matches!(removal.operation, WireOperation::QueueRemove { id, .. } if id == host),
            "{SENT_UNNAMED}"
        );
    }

    #[test]
    fn a_removal_of_a_prompt_the_host_refused_is_answered_and_never_sent() {
        let (requests, sent) = Requests::unserved();
        let queue = CopiedQueue::default();
        let (submitted, mut removal) =
            removing_unanswered(&requests, &sent, &queue, QueueItemId::new());
        queue.replied(submitted.0, None);

        let sends = smol::block_on(name_host_prompt(&Arc::downgrade(&requests), &mut removal));

        let waiting = locked(&requests.open)
            .as_ref()
            .is_some_and(|open| open.waiting.contains_key(&removal.op));
        assert!(!sends && !waiting, "{SENT_UNQUEUED}");
    }

    #[test]
    fn a_reply_answers_the_request_it_names() {
        let (requests, sent) = Requests::unserved();
        let asking = requests.submit(WireOperation::Compact).unwrap();
        let request = sent.try_recv().unwrap();

        requests.replied(request.op, Ok(WireOutcome::Done));

        let outcome = smol::block_on(asking.outcome());
        assert!(matches!(outcome, Ok(WireOutcome::Done)), "{outcome:?}");
    }

    /// FU-NATIVEBOUNDS: a reply whose frame would be over the cap goes out in parts that each
    /// fit, and its asker hears it whole.
    #[test]
    fn a_reply_over_the_frame_cap_reaches_its_asker_in_frames_that_fit() {
        let (requests, sent) = Requests::unserved();
        let asking = requests.submit(WireOperation::Compact).unwrap();
        let op = sent.try_recv().unwrap().op;
        let outcome = WireOutcome::QueueDraft {
            draft: Some(WireDraft {
                text: ESCAPED_LINE.repeat(NATIVE_FRAME_BYTES / ESCAPED_LINE.len() * FRAMES_OVER),
                images: Vec::new(),
                paste_ranges: Vec::new(),
            }),
        };
        let reply = WireReply {
            op,
            result: Ok(outcome.clone()),
        };

        let frames = reply_frames(reply.clone(), reply_bytes(&reply)).unwrap();
        let mut wire = Vec::new();
        for frame in &frames {
            smol::block_on(write_frame(&mut wire, frame)).unwrap();
        }
        let (downstream, _) = flume::unbounded();
        smol::block_on(read_frames(
            wire.as_slice(),
            downstream,
            EndsRequests(Arc::clone(&requests)),
            CopiedQueue::default(),
        ));
        let heard = smol::block_on(asking.outcome());

        let sizes: Vec<usize> = frames
            .iter()
            .map(|frame| serde_json::to_vec(frame).unwrap().len())
            .collect();
        assert!(
            sizes.len() > 1 && sizes.iter().all(|size| *size <= NATIVE_FRAME_BYTES),
            "{UNFITTED}: {sizes:?}"
        );
        assert_eq!(heard.ok(), Some(outcome), "{UNJOINED}");
    }

    #[test]
    fn a_copied_buffers_action_goes_to_the_host() {
        let (requests, sent) = Requests::unserved();

        HostBuffers(Arc::downgrade(&requests)).act(
            CLICKED_BUFFER,
            BUFFER_CLICK_ACTION,
            CLICKED_ROW,
        );

        let request = sent.try_recv().expect(ACTION_UNSENT);
        assert!(
            matches!(
                request.operation,
                WireOperation::BufferAction { buffer_id: CLICKED_BUFFER, ref action, row: CLICKED_ROW }
                    if action == BUFFER_CLICK_ACTION
            ),
            "{ACTION_UNSENT}"
        );
    }
}
