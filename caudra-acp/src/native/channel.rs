//! A native client's channel across a link: the session's snapshot, then its events, the
//! reports its runtime makes to the tab, and the replies to the client's requests, each a frame
//! of its own, until either end lets go.
//!
//! Every frame is its JSON's length, four bytes big-endian, then the JSON. The host sends
//! [`WireChannelFrame`]s and the client sends [`WireRequest`]s only.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::mem;
use std::sync::{Arc, Mutex};

use caudra_agent::GoalHandle;
use caudra_agent::autopilot::AutopilotHandle;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::headless::SessionShares;
use caudra_agent::native::{
    AutomationFeed, BoundarySections, GoalReads, GoalWatch, HostReads, LinkBuffers, McpFeed,
    NATIVE_CHANNEL_FRAME_BYTES, NATIVE_FRAME_BYTES, NativeEncoder, PeerFeed, SentBuffers,
    TabReports, TabSections, TaskWatch, WireBufferUpdate, WireHostSections, WireQueueFrame,
    WireTabReportFrame, WireTabSections, WireTranscriptRef, WireValueRef, frame_chunks, read_frame,
    task_change, write_frame,
};
use caudra_agent::peers::PeerSession;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::restart::RestoredInterruption;
use caudra_agent::session::control::{Controller, SessionControl};
use caudra_agent::session::events::RemoteEvent;
use caudra_agent::session::peer_steward::PeerSlot;
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::session::{SessionResourceSlot, WeakRuntimes};
use caudra_agent::task_guidance::TaskGuidance;
use caudra_agent::workflow::WorkflowHandle;
use caudra_providers::Message;
use caudra_providers::provider::BoxFuture;
use caudra_storage::id::ControllerId;
use flume::Receiver;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use smol::future;
use smol::io::{AsyncRead, AsyncWrite};
#[cfg(test)]
use strum::VariantNames;

use super::backlog::reply_bytes;
use super::host::{ChunkSource, HostRpc, OperationRegistry};
use super::intents::NodeIntents;
use super::rpc::{WireChunk, WireOutcome, WireRead, WireReply, WireRequest};
use crate::locked;
use crate::owner::{NativeAttachment, NativeReads};
use crate::policy::PolicySource;

/// How many encoded bytes of a session's events a link may hold unwritten before the session
/// cuts it, and the link resubscribes from a fresh snapshot.
const LINK_EVENT_BUDGET: usize = 4 * 1024 * 1024;
pub(crate) const COPY_NOT_SERVED: &str =
    "a copy of a session another host runs is served by that host";
/// The first run a tab numbers: one that takes a session up starts counting past its current
/// run, which before the session ran any is 0.
const FIRST_TAB_RUN: u64 = 1;
/// What a reply frame takes around the reply's own JSON.
const REPLY_FRAME_BYTES: usize = r#"{"reply":}"#.len();
const REPLY_PARTS_OVERRUN: &str = "a reply's pieces ran past the length they named";

/// One frame the host sends a native client.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireChannelFrame {
    /// The boundary frame the client installs the session from: first, and again after the
    /// session cut a link that fell behind.
    Snapshot(Box<RawValue>),
    /// One of the session's events, as its native frame.
    Frame(Box<RawValue>),
    /// The answer to one of the client's requests, when its frame fits [`NATIVE_FRAME_BYTES`].
    Reply(WireReply),
    /// A piece of an answer whose frame would be over [`NATIVE_FRAME_BYTES`]. The pieces of one
    /// answer go out back to back, and the client reads them as a [`WireReply`] once it holds
    /// all of them.
    ReplyPart(WireReplyPart),
    /// What the session's runtime reported to the tab that shows it.
    Report(WireTabReportFrame),
    /// The session's goal and autopilot, each time either changed since the link last sent
    /// them, as a [`WireGoalSections`] frame.
    Goal(Box<RawValue>),
    /// The session's background tasks and shell commands, each time they changed since the link
    /// last sent them, as a [`WireTaskSections`](caudra_agent::native::WireTaskSections) frame.
    Tasks(Box<RawValue>),
    /// The events the session's automation runtime announced, and its mirror after them, each
    /// time either changed since the link last sent them, as a
    /// [`WireAutomations`](caudra_agent::native::WireAutomations) frame.
    Automations(Box<RawValue>),
    /// What waits in the session's queue and for each of its running tasks, after the
    /// snapshot and each time a revision moved since the link last sent it, and again after
    /// each queue operation's reply, as a [`WireQueueFrame`] frame.
    Queue(Box<RawValue>),
    /// The session's main transcript each time it changed since the link last named it, ahead
    /// of the event it changed with, which the client reads through [`WireRead::Transcript`].
    Transcript(WireTranscriptRef),
    /// What changed in a live tool buffer the link sent, as a
    /// [`WireBufferUpdate`]: at most once per round while the buffer changes, and once more,
    /// ahead of the event, as the call that writes it settles.
    Buffer(Box<RawValue>),
    /// The MCP servers the session runs on, with their prompts and resources, each time they
    /// published another snapshot since the link last sent them, as a
    /// [`WireMcp`](caudra_agent::native::WireMcp) frame. A client holds none until the first.
    Mcp(Box<RawValue>),
    /// The session's peer registration each time it changed since the link last sent it, with
    /// what became of its group work since, which the link took for its client alone, as a
    /// [`WirePeerFrame`](caudra_agent::native::WirePeerFrame) frame. A session that never
    /// registered sends none.
    Peer(Box<RawValue>),
}

/// A piece of a reply's JSON, which takes `length` bytes whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireReplyPart {
    pub length: usize,
    pub text: String,
}

/// The pieces of the reply a client is reading, joined as they come.
#[derive(Default)]
pub(super) struct ReplyParts(String);

impl ReplyParts {
    /// The reply `part` completes, or `None` while pieces of it are still to come. A reply
    /// longer than a frame may be, or pieces past the length they named, fail the channel.
    pub(super) fn join(&mut self, part: WireReplyPart) -> io::Result<Option<WireReply>> {
        let WireReplyPart { length, text } = part;
        if length > NATIVE_CHANNEL_FRAME_BYTES || self.0.len() + text.len() > length {
            return Err(io::Error::new(ErrorKind::InvalidData, REPLY_PARTS_OVERRUN));
        }
        self.0.push_str(&text);
        if self.0.len() < length {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&mem::take(&mut self.0))?))
    }
}

/// The frames `reply`, whose JSON takes `length` bytes, goes out in: one reply frame when it
/// fits [`NATIVE_FRAME_BYTES`], else its JSON in pieces that each fit.
pub(super) fn reply_frames(reply: WireReply, length: usize) -> io::Result<Vec<WireChannelFrame>> {
    if length + REPLY_FRAME_BYTES <= NATIVE_FRAME_BYTES {
        return Ok(vec![WireChannelFrame::Reply(reply)]);
    }
    let json = serde_json::to_string(&reply)?;
    Ok(frame_chunks(&json)
        .map(|text| {
            WireChannelFrame::ReplyPart(WireReplyPart {
                length,
                text: text.to_owned(),
            })
        })
        .collect())
}

/// The controllers a host's hubs name, each with one id and one record of its operations
/// across every link it opens to the host.
#[derive(Default)]
pub struct LinkControllers(Mutex<HashMap<String, NamedController>>);

struct NamedController {
    controller: Controller,
    operations: Arc<OperationRegistry>,
    attachments: u64,
}

impl LinkControllers {
    /// The controller a hub names `label`, the generation of the attachment it opens now, and
    /// its operations.
    fn attach(&self, label: String) -> (Controller, u64, Arc<OperationRegistry>) {
        let mut named = locked(&self.0);
        let named = named
            .entry(label.clone())
            .or_insert_with(|| NamedController {
                controller: Controller {
                    id: ControllerId::generate(),
                    label,
                },
                operations: Arc::default(),
                attachments: 0,
            });
        named.attachments += 1;
        (
            named.controller.clone(),
            named.attachments,
            Arc::clone(&named.operations),
        )
    }
}

/// A session the host joined a client across a link to, admitted under the link's policy.
pub struct NativeLink {
    control: Arc<dyn SessionControl>,
    reads: NativeReads,
    intents: NodeIntents,
    policy: Option<PolicySource>,
    /// Whether the client only observes the session, and is refused whatever would change it.
    read_only: bool,
}

impl NativeLink {
    /// Admits `attachment` while `policy` lets a hub reach the session as it runs now, as it
    /// does again for each request the client makes. The session hands the client's runs no id
    /// below the first a tab numbers, as a tab taking it up in place retires them. A
    /// `read_only` client only observes the session.
    pub fn admit(
        attachment: NativeAttachment,
        policy: Option<PolicySource>,
        read_only: bool,
    ) -> Result<Self, String> {
        let NativeAttachment {
            control, mut reads, ..
        } = attachment;
        let intents = reads.intents.take().ok_or(COPY_NOT_SERVED)?;
        admitted(policy.as_ref(), &reads.permissions)?;
        reads.cancels.retire_unstarted_below(FIRST_TAB_RUN);
        Ok(Self {
            control,
            reads,
            intents,
            policy,
            read_only,
        })
    }

    /// Serves the session to the client a hub names `controller` over `input` and `output`
    /// until the client lets go, the channel fails, or the session ends. Lets go of what the
    /// client held of the session before it returns.
    pub async fn serve(
        self,
        controllers: &LinkControllers,
        controller: String,
        mut input: impl AsyncRead + Unpin,
        mut output: impl AsyncWrite + Unpin,
    ) {
        let Self {
            control,
            reads,
            intents,
            policy,
            read_only,
        } = self;
        let NativeReads {
            events,
            queue,
            restored,
            resources,
            shares,
            permissions,
            tab_reports,
            goal,
            autopilot,
            runtimes,
            mcp,
            task_guidance,
            ..
        } = reads;
        let mut automations = AutomationFeed::subscribe(&runtimes);
        let mut servers = McpFeed::new(mcp);
        let peer_slot = shares.peer.clone();
        let mut peer = PeerFeed::new(peer_slot.clone());
        let (controller, generation, operations) = controllers.attach(controller);
        let reports = TabReports::new(&tab_reports, Some(controller.id));
        let goals = Goals { goal, autopilot };
        let (tap, mut buffers) = LinkBuffers::new();
        let mut listings = Listings {
            queue,
            guidance: task_guidance.clone(),
            sent: None,
        };
        let encoder = Arc::new(
            NativeEncoder::new(Arc::new(JoinedSections {
                restored: restored.clone(),
                resources: resources.clone(),
                runtimes: runtimes.downgrade(),
                shares,
                tab: reports.sections(),
                goals: goals.clone(),
            }))
            .following(tap),
        );
        let mut tasks = Tasks {
            resources: resources.clone(),
            watch: TaskWatch::default(),
        };
        let mut transcripts = Transcripts {
            resources: resources.clone(),
            sent: None,
        };
        let rpc = HostRpc::new(
            control,
            controller,
            generation,
            Arc::new(intents.under(policy.clone())),
            operations,
            Arc::new(LinkChunks {
                encoder: Arc::clone(&encoder),
                resources,
                restored,
                peer: peer_slot,
                buffers: buffers.sent(),
            }),
            task_guidance,
        )
        .read_only(read_only);
        let (requests, incoming) = flume::bounded(0);
        let (replies, answered) = flume::unbounded();
        let reading = async move {
            loop {
                let request = match read_frame::<WireRequest>(&mut input).await {
                    Ok(Some(request)) => request,
                    Ok(None) => return,
                    Err(error) => {
                        tracing::debug!(%error, "a native client sent a frame the host cannot read");
                        return;
                    }
                };
                if requests.send_async(request).await.is_err() {
                    return;
                }
            }
        };
        let writing = async {
            let mut subscription = events.subscribe_remote(LINK_EVENT_BUDGET, encoder.clone());
            let mut snapshot = Some(subscription.snapshot.clone());
            let mut watch = GoalWatch::default();
            let goal_changes = goals.reads().changes();
            let mut task_wakes = tasks.wakes();
            let queue_wakes = listings.wakes();
            loop {
                let mut replied = 0;
                let frames = if let Some(snapshot) = snapshot.take() {
                    // Taken before the snapshot reads them, so a change made in between still
                    // goes out after it.
                    watch.changed(goals.reads());
                    tasks.watch.forget();
                    automations.snapshot_taken();
                    listings.sent = None;
                    transcripts.snapshot_taken();
                    let frame = encoder.snapshot_frame(&snapshot);
                    // After the frame, which tells the link of the running buffers it carries.
                    buffers.snapshot_taken(snapshot.sequence);
                    frame
                        .and_then(raw)
                        .map(|snapshot| vec![WireChannelFrame::Snapshot(snapshot)])
                } else {
                    let woken = async {
                        match &task_wakes {
                            Some(wakes) => Downstream::Tasks(wakes.recv_async().await.is_ok()),
                            None => future::pending().await,
                        }
                    };
                    let announced = async {
                        automations.woken().await;
                        Downstream::Automations
                    };
                    let printed = async {
                        buffers.changed().await;
                        Downstream::Buffers
                    };
                    let published = async {
                        servers.woken().await;
                        Downstream::Mcp
                    };
                    let registered = async {
                        peer.woken().await;
                        Downstream::Peer
                    };
                    match future::or(
                        future::or(
                            async { Downstream::Event(subscription.recv_async().await) },
                            async {
                                goal_changes.next().await;
                                Downstream::Goals
                            },
                        ),
                        future::or(
                            async { Downstream::Reply(answered.recv_async().await) },
                            future::or(
                                async { Downstream::Reports(reports.next().await) },
                                future::or(
                                    woken,
                                    future::or(
                                        announced,
                                        future::or(
                                            async {
                                                let _ = queue_wakes.recv_async().await;
                                                Downstream::Queue
                                            },
                                            future::or(printed, future::or(published, registered)),
                                        ),
                                    ),
                                ),
                            ),
                        ),
                    )
                    .await
                    {
                        // The goal goes out ahead of an event it changed with, so a client's
                        // copy holds the goal an announcement names once the announcement lands.
                        // A settled call's last buffer update goes out ahead of the event too, so
                        // the client's copy holds every line the call wrote once it settles.
                        Downstream::Event(Ok(RemoteEvent::Envelope(envelope))) => {
                            let last = buffers.writing(envelope.sequence);
                            goals.frame(&mut watch, &encoder).and_then(|goal| {
                                let last = buffer_frames(last, &encoder)?;
                                let event = WireChannelFrame::Frame(raw(envelope.bytes.to_vec())?);
                                Ok(goal
                                    .into_iter()
                                    .chain(transcripts.frame())
                                    .chain(last)
                                    .chain([event])
                                    .collect())
                            })
                        }
                        Downstream::Event(Ok(RemoteEvent::Resync { .. })) => {
                            subscription =
                                events.subscribe_remote(LINK_EVENT_BUDGET, encoder.clone());
                            snapshot = Some(subscription.snapshot.clone());
                            continue;
                        }
                        Downstream::Reply(Ok(reply)) => {
                            listings.heard(&reply);
                            replied = reply_bytes(&reply);
                            reply_frames(reply, replied)
                        }
                        Downstream::Reports(frames) => {
                            Ok(frames.into_iter().map(WireChannelFrame::Report).collect())
                        }
                        Downstream::Tasks(woken) => {
                            if !woken {
                                task_wakes = None;
                            }
                            Ok(Vec::new())
                        }
                        Downstream::Automations
                        | Downstream::Goals
                        | Downstream::Queue
                        | Downstream::Buffers
                        | Downstream::Mcp
                        | Downstream::Peer => Ok(Vec::new()),
                        Downstream::Event(Err(_)) | Downstream::Reply(Err(_)) => return,
                    }
                };
                let written = match frames.and_then(|mut frames| {
                    frames.extend(goals.frame(&mut watch, &encoder)?);
                    frames.extend(tasks.frame(&encoder)?);
                    frames.extend(automation_frame(&mut automations, &encoder)?);
                    frames.extend(listings.frame(&encoder)?);
                    frames.extend(transcripts.frame());
                    frames.extend(buffer_frames(buffers.updates(), &encoder)?);
                    frames.extend(mcp_frame(&mut servers, &encoder)?);
                    frames.extend(peer_frame(&mut peer, &encoder)?);
                    Ok(frames)
                }) {
                    Ok(frames) => write_frames(&mut output, &frames).await,
                    Err(error) => Err(error),
                };
                if let Err(error) = written {
                    tracing::debug!(%error, "a native channel stopped taking frames");
                    return;
                }
                rpc.written(replied);
            }
        };
        let serving = rpc.serve(incoming, replies, || {
            admitted(policy.as_ref(), &permissions)
        });
        future::zip(future::or(reading, writing), serving).await;
    }
}

enum Downstream<E, R> {
    Goals,
    Event(E),
    Reply(R),
    Reports(Vec<WireTabReportFrame>),
    /// The task runtime may have changed, `false` once it stopped telling.
    Tasks(bool),
    /// The session's queue may have changed.
    Queue,
    /// The automation runtime announced an event or booted.
    Automations,
    /// A live buffer the link follows changed, and a round of updates is due.
    Buffers,
    /// The session's MCP servers published another snapshot.
    Mcp,
    /// The session's peer registration or its group work changed.
    Peer,
}

async fn write_frames(
    output: &mut (impl AsyncWrite + Unpin),
    frames: &[WireChannelFrame],
) -> io::Result<()> {
    for frame in frames {
        write_frame(output, frame).await?;
    }
    Ok(())
}

/// Refuses while `policy` keeps a hub from a session running in the mode `permissions` hold.
fn admitted(policy: Option<&PolicySource>, permissions: &PermissionManager) -> Result<(), String> {
    policy.map_or(Ok(()), |policy| policy().admit_native(&permissions.mode()))
}

/// The automations frame, when the runtime announced an event or published another mirror since
/// the link last sent one.
fn automation_frame(
    automations: &mut AutomationFeed,
    encoder: &NativeEncoder,
) -> io::Result<Option<WireChannelFrame>> {
    automations
        .frame()
        .map(|frame| {
            let json = serde_json::to_vec(&frame)?;
            raw(encoder.fit(json)?).map(WireChannelFrame::Automations)
        })
        .transpose()
}

/// The MCP frame, when the link owes one or the servers published another snapshot since it
/// sent one.
fn mcp_frame(
    servers: &mut McpFeed,
    encoder: &NativeEncoder,
) -> io::Result<Option<WireChannelFrame>> {
    servers
        .frame()
        .map(|frame| {
            let json = serde_json::to_vec(&frame)?;
            raw(encoder.fit(json)?).map(WireChannelFrame::Mcp)
        })
        .transpose()
}

/// The peer frame, when the registration changed since the link last sent it, or its work
/// moved.
fn peer_frame(
    peer: &mut PeerFeed,
    encoder: &NativeEncoder,
) -> io::Result<Option<WireChannelFrame>> {
    peer.frame()
        .map(|frame| {
            let json = serde_json::to_vec(&frame)?;
            raw(encoder.fit(json)?).map(WireChannelFrame::Peer)
        })
        .transpose()
}

fn buffer_frames(
    updates: Vec<WireBufferUpdate>,
    encoder: &NativeEncoder,
) -> io::Result<Vec<WireChannelFrame>> {
    updates
        .iter()
        .map(|update| {
            let json = serde_json::to_vec(update)?;
            raw(encoder.fit(json)?).map(WireChannelFrame::Buffer)
        })
        .collect()
}

fn raw(json: Vec<u8>) -> io::Result<Box<RawValue>> {
    let json =
        String::from_utf8(json).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    Ok(RawValue::from_string(json)?)
}

/// What a joined client's snapshot carries besides the session's own, read as the session
/// stands, and the tab sections of the client's attachment as of the last report it took.
struct JoinedSections {
    restored: RestoredInterruption,
    resources: SessionResourceSlot,
    runtimes: WeakRuntimes,
    shares: SessionShares,
    tab: TabSections,
    goals: Goals,
}

/// The session's goal and autopilot, which a link sends again after each frame that leaves
/// them changed.
#[derive(Clone)]
struct Goals {
    goal: GoalHandle,
    autopilot: Option<AutopilotHandle>,
}

impl Goals {
    fn reads(&self) -> GoalReads<'_> {
        GoalReads {
            goal: &self.goal,
            autopilot: self.autopilot.as_ref(),
        }
    }

    /// The goal frame, when either section changed since `watch` last saw them.
    fn frame(
        &self,
        watch: &mut GoalWatch,
        encoder: &NativeEncoder,
    ) -> io::Result<Option<WireChannelFrame>> {
        watch
            .changed(self.reads())
            .map(|sections| {
                let json = serde_json::to_vec(&sections)?;
                raw(encoder.fit(json)?).map(WireChannelFrame::Goal)
            })
            .transpose()
    }
}

impl BoundarySections for JoinedSections {
    fn host(&self) -> WireHostSections {
        HostReads {
            effective_model: &self.shares.effective_model_slot.load(),
            execution_mode: &self.shares.execution_mode.load(),
            restored: &self.restored,
            resources: &self.resources.load(),
            runtimes: self.runtimes.upgrade().as_ref(),
            goals: self.goals.reads(),
        }
        .sections()
    }

    fn tab(&self) -> WireTabSections {
        self.tab.load()
    }
}

/// What a link answers reads from: the values and frames its encoder held, and the session's
/// transcript as it stands.
struct LinkChunks {
    encoder: Arc<NativeEncoder>,
    resources: SessionResourceSlot,
    restored: RestoredInterruption,
    peer: PeerSlot,
    buffers: SentBuffers,
}

impl ChunkSource for LinkChunks {
    fn read(&self, read: &WireRead) -> Option<WireChunk> {
        match read {
            WireRead::Transcript { reference, start } => reference
                .read(&self.resources.load().history.load(), *start)
                .map(WireChunk::Transcript),
            WireRead::Value { reference, start } => {
                self.encoder.read(reference, *start).map(WireChunk::Value)
            }
        }
    }

    fn tasks(&self) -> Option<BackgroundTasks> {
        self.resources.load().background.clone()
    }

    fn workflow(&self) -> Option<WorkflowHandle> {
        self.resources.load().workflow.clone()
    }

    fn hold(&self, json: String) -> WireValueRef {
        self.encoder.hold(json)
    }

    fn interrupted_transcript(&self, task_id: &str) -> Option<Arc<Vec<Message>>> {
        self.restored.transcript(task_id)
    }

    fn peer(&self) -> Option<PeerSession> {
        self.peer.current()
    }

    fn sent_buffer(&self, buffer_id: u64) -> bool {
        self.buffers.holds(buffer_id)
    }
}

/// The session's background tasks and shell commands, which a link sends again each time they
/// changed.
struct Tasks {
    resources: SessionResourceSlot,
    watch: TaskWatch,
}

impl Tasks {
    /// Wakes once at first, then after each change of the task runtime the session had then.
    fn wakes(&self) -> Option<Receiver<()>> {
        let tasks = self.resources.load().background.clone()?;
        let (wake, wakes) = flume::bounded(1);
        smol::spawn(async move {
            loop {
                let changed = task_change(&tasks);
                if wake.send_async(()).await.is_err() {
                    return;
                }
                changed.await;
            }
        })
        .detach();
        Some(wakes)
    }

    /// The tasks frame, when they changed since the link last sent them.
    fn frame(&mut self, encoder: &NativeEncoder) -> io::Result<Option<WireChannelFrame>> {
        let Some(tasks) = self.resources.load().background.clone() else {
            return Ok(None);
        };
        self.watch
            .changed(&tasks)
            .map(|sections| {
                let json = serde_json::to_vec(&sections)?;
                raw(encoder.fit(json)?).map(WireChannelFrame::Tasks)
            })
            .transpose()
    }
}

/// The session's main transcript, which a link names again each time it changed.
struct Transcripts {
    resources: SessionResourceSlot,
    /// The transcript the link named last, `None` before the first snapshot.
    sent: Option<WireTranscriptRef>,
}

impl Transcripts {
    /// Takes the transcript a snapshot about to be read names as sent: one changed in between
    /// still goes out after it.
    fn snapshot_taken(&mut self) {
        self.sent = Some(self.current());
    }

    fn current(&self) -> WireTranscriptRef {
        WireTranscriptRef::of(&self.resources.load().history.load())
    }

    /// The transcript frame, when the transcript changed since the link last named it.
    fn frame(&mut self) -> Option<WireChannelFrame> {
        let current = self.current();
        if self.sent == Some(current) {
            return None;
        }
        self.sent = Some(current);
        Some(WireChannelFrame::Transcript(current))
    }
}

/// Whether `reply` answers an operation on the session's queue, which a client tells apart from
/// the listings before it by the listing after it.
fn answers_queue(reply: &WireReply) -> bool {
    matches!(
        reply.result,
        Ok(WireOutcome::Flag { .. }
            | WireOutcome::Done
            | WireOutcome::QueueAdmission { .. }
            | WireOutcome::QueueDraft { .. }
            | WireOutcome::QueueRemoved { .. })
    )
}

/// The session's queue and what waits for each of its running tasks, which a link sends again
/// each time a revision moved.
struct Listings {
    queue: SessionQueue,
    guidance: Option<TaskGuidance>,
    /// The revisions the link sent last, `None` when it owes the client a listing.
    sent: Option<ListedRevisions>,
}

/// The queue's revision, and each listed task's with its id.
type ListedRevisions = (u64, Vec<(String, u64)>);

impl Listings {
    /// Wakes once at first, then after each move of the queue's revision, each change of the
    /// tasks' guidance, and each claim from a task's queue, which moves only its revision.
    fn wakes(&self) -> Receiver<()> {
        let revision = self.queue.sender().revision();
        let guidance = self.guidance.clone();
        let changes = guidance.as_ref().map(TaskGuidance::changes);
        let (wake, wakes) = flume::bounded(1);
        smol::spawn(async move {
            loop {
                let seen = revision.get();
                let held = guidance
                    .as_ref()
                    .map(TaskGuidance::revisions)
                    .unwrap_or_default();
                let claims = held.into_iter().fold(
                    Box::pin(future::pending()) as BoxFuture<'static, ()>,
                    |earlier, held| {
                        let seen = held.get();
                        Box::pin(future::or(
                            earlier,
                            async move { held.moved_from(seen).await },
                        ))
                    },
                );
                if wake.send_async(()).await.is_err() {
                    return;
                }
                let changed = async {
                    let Some(changes) = &changes else {
                        return future::pending().await;
                    };
                    if changes.recv_async().await.is_err() {
                        return future::pending().await;
                    }
                    changes.try_iter().for_each(drop);
                };
                future::or(revision.moved_from(seen), future::or(changed, claims)).await;
            }
        })
        .detach();
        wakes
    }

    /// Owes the client a listing once `reply` answered an operation on a queue, the session's
    /// or a task's.
    fn heard(&mut self, reply: &WireReply) {
        if answers_queue(reply) {
            self.sent = None;
        }
    }

    /// The queue frame, when the link owes one or a revision moved since it sent one.
    fn frame(&mut self, encoder: &NativeEncoder) -> io::Result<Option<WireChannelFrame>> {
        let Some(frame) = self.owed() else {
            return Ok(None);
        };
        let json = serde_json::to_vec(&frame)?;
        raw(encoder.fit(json)?).map(|frame| Some(WireChannelFrame::Queue(frame)))
    }

    fn owed(&mut self) -> Option<WireQueueFrame> {
        let listing = self.queue.listing();
        let frame = WireQueueFrame::of(&listing, self.guidance.as_ref());
        let listed = (
            listing.revision,
            frame
                .tasks
                .iter()
                .flatten()
                .map(|task| (task.task_id.clone(), task.listing.revision))
                .collect(),
        );
        if self.sent.as_ref() == Some(&listed) {
            return None;
        }
        self.sent = Some(listed);
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use serde_json::json;
    use test_case::test_case;

    use std::sync::Arc;
    use std::time::Duration;

    use caudra_agent::native::{NATIVE_CHANNEL_FRAME_BYTES, WireQueueFrame};
    use caudra_agent::session::queue::queue;
    use caudra_agent::session::session_queue::SessionQueue;
    use caudra_agent::task_guidance::{GuidanceEnd, TaskGuidance};
    use caudra_agent::{QueueItemId, SteeringQueue, SteeringQueueReceiver};
    use smol::{Timer, future};

    use super::{Listings, WireChannelFrame, read_frame, write_frame};
    use crate::native::WireRequest;
    use crate::native::rpc::{OperationId, WireOutcome, WireReply};
    use crate::test_support::{guidance_input, hold_task};

    const UNKNOWN: &str = "teleport";
    const GUIDED_TASK: &str = "guided-task";
    const GUIDANCE: &str = "check the parser";
    const ANSWERED_OP: OperationId = OperationId(1);
    const WAKE_WITHIN: Duration = Duration::from_secs(30);
    const UNLISTED: &str = "a link must send the guidance waiting for each task it owes a listing";
    const LISTED_UNMOVED: &str = "a link must send no listing while nothing moved";
    const UNWOKEN: &str = "a claim from a task's queue must wake the link";
    const TASKS_INVENTED: &str = "a host without task guidance must send no task listings";

    fn listings(guidance: Option<TaskGuidance>) -> Listings {
        Listings {
            queue: SessionQueue::new(queue().0, Arc::default(), Arc::new(|| None)),
            guidance,
            sent: None,
        }
    }

    /// A registry holding [`GUIDED_TASK`] with [`GUIDANCE`] waiting, its id, and the queue the
    /// task reads with the reader that keeps it read.
    fn guided() -> (
        TaskGuidance,
        QueueItemId,
        SteeringQueue,
        SteeringQueueReceiver,
    ) {
        let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
        let (queue, reader) = hold_task(&registry, GUIDED_TASK);
        let id = registry
            .guide(GUIDED_TASK, guidance_input(GUIDANCE), false, None)
            .expect(UNLISTED)
            .id;
        (registry, id, queue, reader)
    }

    /// What `frame` lists waiting for [`GUIDED_TASK`], `None` when it lists no tasks at all.
    fn task_texts(frame: &WireQueueFrame) -> Option<Vec<String>> {
        let tasks = frame.tasks.as_ref()?;
        Some(
            tasks
                .iter()
                .filter(|task| task.task_id == GUIDED_TASK)
                .flat_map(|task| task.listing.items.iter().map(|item| item.text.clone()))
                .collect(),
        )
    }

    #[test_case(WireOutcome::Flag { value: true } ; "flag")]
    #[test_case(WireOutcome::Done ; "done")]
    #[test_case(WireOutcome::QueueDraft { draft: None } ; "draft")]
    #[test_case(WireOutcome::QueueRemoved { removed: None } ; "removed")]
    fn a_task_reply_is_followed_by_the_task_listing(outcome: WireOutcome) {
        let (registry, _, _queue, _reader) = guided();
        let mut listings = listings(Some(registry));
        let first = listings.owed();
        let unmoved = listings.owed();

        listings.heard(&WireReply {
            op: ANSWERED_OP,
            result: Ok(outcome),
        });
        let followed = listings.owed();

        assert_eq!(
            first.as_ref().and_then(task_texts),
            Some(vec![GUIDANCE.to_owned()]),
            "{UNLISTED}"
        );
        assert!(unmoved.is_none(), "{LISTED_UNMOVED}");
        assert_eq!(
            followed.as_ref().and_then(task_texts),
            Some(vec![GUIDANCE.to_owned()]),
            "{UNLISTED}"
        );
    }

    /// A task reading its guidance moves only its queue's revision and publishes no change, so
    /// the link watches each listed queue's revision.
    #[test]
    fn a_claim_wakes_the_link_and_lists_the_task_again() {
        let (registry, id, queue, _reader) = guided();
        let mut listings = listings(Some(registry));
        let wakes = listings.wakes();
        let woke = |wakes: &flume::Receiver<()>| {
            smol::block_on(future::or(
                async { wakes.recv_async().await.is_ok() },
                async {
                    Timer::after(WAKE_WITHIN).await;
                    false
                },
            ))
        };
        let first = woke(&wakes) && listings.owed().is_some();

        assert!(queue.remove(id).is_some());
        let claimed = woke(&wakes);
        let listed = listings.owed();

        assert!(first, "{UNLISTED}");
        assert!(claimed, "{UNWOKEN}");
        assert_eq!(
            listed.as_ref().and_then(task_texts),
            Some(Vec::new()),
            "{UNLISTED}"
        );
    }

    #[test_case(None ; "without_task_guidance")]
    #[test_case(Some(TaskGuidance::new(GuidanceEnd::Withdraw)) ; "holding_no_task")]
    fn a_listing_names_tasks_only_from_a_host_with_task_guidance(guidance: Option<TaskGuidance>) {
        let held = guidance.is_some();
        let frame = listings(guidance).owed().expect(UNLISTED);

        let json = serde_json::to_value(&frame).unwrap();

        assert_eq!(json.get("tasks").is_some(), held, "{TASKS_INVENTED}");
        assert_eq!(task_texts(&frame).is_some(), held, "{TASKS_INVENTED}");
    }

    fn framed(json: &serde_json::Value) -> Vec<u8> {
        let mut framed = Vec::new();
        smol::block_on(write_frame(&mut framed, json)).unwrap();
        framed
    }

    #[test]
    fn an_unknown_operation_fails_the_request() {
        let framed = framed(&json!({ "op": 1, "operation": { "type": UNKNOWN } }));

        let read = smol::block_on(read_frame::<WireRequest>(&mut framed.as_slice()));

        assert_eq!(read.unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn an_unknown_frame_fails_the_client() {
        let framed = framed(&json!({ UNKNOWN: {} }));

        let read = smol::block_on(read_frame::<WireChannelFrame>(&mut framed.as_slice()));

        assert_eq!(read.unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test_case(NATIVE_CHANNEL_FRAME_BYTES + 1 ; "just_over")]
    #[test_case(u32::MAX as usize ; "the_most_a_length_says")]
    fn a_frame_over_the_limit_is_refused_before_it_is_read(length: usize) {
        let header = u32::try_from(length).unwrap().to_be_bytes();

        let read = smol::block_on(read_frame::<WireRequest>(&mut header.as_slice()));

        assert_eq!(read.unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn a_channel_ended_between_frames_reads_as_its_end() {
        let read = smol::block_on(read_frame::<WireRequest>(&mut [].as_slice()));

        assert!(read.unwrap().is_none());
    }
}
