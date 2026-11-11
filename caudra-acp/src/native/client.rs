//! The client half of a native channel: what a front end opens a session its host runs
//! through, as a tab's [`NativeAttachment`]. It installs the host's snapshot, reads what the
//! host held for the link, and keeps the session's copy current from every frame after it.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use caudra_agent::native::{
    HeldReader, MirrorError, SessionCopy, StandIns, WireTranscriptChunk, WireTranscriptRef,
    WireValueChunk, WireValueRef,
};
use caudra_agent::session::control::{ControlCapabilities, SessionController};
use caudra_agent::{CancelMap, GoalHandle};
use flume::{Receiver, Sender};
use smol::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use super::channel::{WireChannelFrame, read_frame, write_frame};
use super::rpc::{
    OperationId, WireChunk, WireOperation, WireOutcome, WireRead, WireRequest, WireResult,
};
use crate::locked;
use crate::owner::{AttachedSession, NativeAttachment, NativeReads};
use crate::server::TabParams;

const NO_SNAPSHOT: &str = "the host ended the channel before it sent the session's snapshot";
const NOT_A_SNAPSHOT: &str = "the host's first frame was not the session's snapshot";
const NO_SESSION: &str = "the host's snapshot named no session";
const NO_MODEL: &str = "a remote tab shows its own model, and this tab named none";
const NO_PERMISSIONS: &str =
    "a remote tab asks through its own permissions, and this tab named none";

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
}

/// The client's end of the channel: the requests it writes, and who waits on each reply.
struct Requests {
    outgoing: Sender<WireRequest>,
    waiting: Mutex<HashMap<OperationId, Sender<WireResult>>>,
    ids: Arc<OperationIds>,
}

impl Requests {
    /// What the host replied to `operation`: `None` once the channel ended first.
    async fn ask(&self, operation: WireOperation) -> Option<WireResult> {
        let op = self.ids.next();
        let (reply, replied) = flume::bounded(1);
        locked(&self.waiting).insert(op, reply);
        self.outgoing.send(WireRequest { op, operation }).ok()?;
        replied.recv_async().await.ok()
    }

    async fn read(&self, read: WireRead) -> Option<WireChunk> {
        match self.ask(WireOperation::Read { read }).await? {
            Ok(WireOutcome::Chunk { chunk }) => chunk,
            _ => None,
        }
    }

    fn replied(&self, op: OperationId, result: WireResult) {
        if let Some(reply) = locked(&self.waiting).remove(&op) {
            let _ = reply.send(result);
        }
    }
}

struct Reader(Arc<Requests>);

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
    let requests_out = Arc::new(Requests {
        outgoing,
        waiting: Mutex::default(),
        ids,
    });
    let writing = smol::spawn(write_requests(output, requests));
    let reading = smol::spawn(read_frames(input, frames, Arc::clone(&requests_out)));
    let reader = Reader(requests_out);
    let snapshot = match downstream.recv_async().await {
        Ok(Downstream::Snapshot(snapshot)) => snapshot,
        Ok(Downstream::Frame(_)) => return Err(NOT_A_SNAPSHOT.into()),
        Err(_) => return Err(NO_SNAPSHOT.into()),
    };
    let path_locks = tab.runtime.path_locks.clone().unwrap_or_default();
    let copy = SessionCopy::open(&snapshot, &reader, model_slot, path_locks)
        .await
        .map_err(|error| error.to_string())?;
    let events = copy.events().subscribe_envelopes();
    let session_id = events.snapshot.session_id.ok_or(NO_SESSION)?;
    let StandIns {
        queue,
        btw_prompt,
        tools_preview,
        runtimes,
        resources,
    } = copy.stand_ins(session_id);
    let (control, _) = SessionController::channel(ControlCapabilities::default());
    let reads = NativeReads {
        events: copy.events().clone(),
        queue,
        cancels: Arc::default(),
        subagent_cancels: Arc::new(CancelMap::new()),
        answers: Arc::clone(&resources.load().answers),
        permissions,
        goal: GoalHandle::default(),
        autopilot: None,
        context: Default::default(),
        btw_prompt,
        tools_preview,
        background: None,
        workflow: None,
        runtimes,
        automation_events: Default::default(),
        mcp: Default::default(),
        restored: Default::default(),
        resources,
        shares: copy.shares().clone(),
        intents: None,
    };
    let following = smol::spawn(follow(copy, downstream, reader));
    Ok(NativeAttachment {
        control: Arc::new(control),
        events,
        reads,
        session: Some(AttachedSession::channel([reading, following], writing)),
    })
}

/// Writes each request until nobody can ask any more, then ends the channel, which the host
/// hears as the client letting go.
async fn write_requests(mut output: impl AsyncWrite + Unpin, requests: Receiver<WireRequest>) {
    while let Ok(request) = requests.recv_async().await {
        if let Err(error) = write_frame(&mut output, &request).await {
            tracing::debug!(%error, "a native channel stopped taking requests");
            return;
        }
    }
    let _ = output.close().await;
}

/// Hands each reply to whoever waits on it and every other frame to `frames`, until the host
/// ends the channel. Whoever still waits then hears it ended.
async fn read_frames(
    mut input: impl AsyncRead + Unpin,
    frames: Sender<Downstream>,
    requests: Arc<Requests>,
) {
    loop {
        let downstream = match read_frame::<WireChannelFrame>(&mut input).await {
            Ok(Some(WireChannelFrame::Reply(reply))) => {
                requests.replied(reply.op, reply.result);
                continue;
            }
            Ok(Some(WireChannelFrame::Snapshot(snapshot))) => {
                Downstream::Snapshot(snapshot.get().as_bytes().to_vec())
            }
            Ok(Some(WireChannelFrame::Frame(frame))) => {
                Downstream::Frame(frame.get().as_bytes().to_vec())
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
    locked(&requests.waiting).clear();
}

/// Keeps `copy` current from every frame after its snapshot. A frame it cannot take ends the
/// copy, which a front end shows as the session closing, never as a guess.
async fn follow(mut copy: SessionCopy, frames: Receiver<Downstream>, reader: Reader) {
    while let Ok(frame) = frames.recv_async().await {
        let taken: Result<(), MirrorError> = match frame {
            Downstream::Snapshot(snapshot) => {
                copy.resync(&snapshot, &reader).await.map_err(Into::into)
            }
            Downstream::Frame(frame) => copy.take(&frame, &reader).await,
        };
        if let Err(error) = taken {
            tracing::warn!(%error, "a remote session's copy took a frame it cannot follow, closing it");
            break;
        }
    }
    copy.events().close();
}
