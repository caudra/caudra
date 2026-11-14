//! A native client's channel across a link: the session's snapshot, then its events, the
//! reports its runtime makes to the tab, and the replies to the client's requests, each a frame
//! of its own, until either end lets go.
//!
//! Every frame is its JSON's length, four bytes big-endian, then the JSON. The host sends
//! [`WireChannelFrame`]s and the client sends [`WireRequest`]s only.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::sync::{Arc, Mutex};

use caudra_agent::GoalHandle;
use caudra_agent::autopilot::AutopilotHandle;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::headless::SessionShares;
use caudra_agent::native::{
    AutomationFeed, BoundarySections, GoalReads, GoalWatch, HostReads, LinkBuffers, McpFeed,
    NativeEncoder, PeerFeed, Project, TabReports, TabSections, TaskWatch, WireBufferUpdate,
    WireHostSections, WireTabReportFrame, WireTabSections, WireTranscriptRef, WireValueRef,
    read_frame, task_change, write_frame,
};
use caudra_agent::peers::PeerSession;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::restart::RestoredInterruption;
use caudra_agent::session::control::{Controller, SessionControl};
use caudra_agent::session::events::RemoteEvent;
use caudra_agent::session::peer_steward::PeerSlot;
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::session::{RunCancels, SessionResourceSlot, SharedBtwPrompt, WeakRuntimes};
use caudra_agent::workflow::WorkflowHandle;
use caudra_providers::Message;
use caudra_storage::id::CaudraId;
use flume::Receiver;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use smol::future;
use smol::io::{AsyncRead, AsyncWrite};
#[cfg(test)]
use strum::VariantNames;

use super::host::{ChunkSource, HostRpc, OperationRegistry};
use super::intents::NodeIntents;
use super::rpc::{WireChunk, WireControlError, WireOutcome, WireRead, WireReply, WireRequest};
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
    Reply(WireReply),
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
    /// What waits in the session's queue, after the snapshot and each time the queue's
    /// revision moved since the link last sent it, and again after each queue operation's
    /// reply, as a [`WireQueueListing`](caudra_agent::native::WireQueueListing) frame.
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
                    id: CaudraId::generate(),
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
}

impl NativeLink {
    /// Admits `attachment` while `policy` lets a hub reach the session as it runs now, as it
    /// does again for each request the client makes. The session hands the client's runs no id
    /// below the first a tab numbers, as a tab taking it up in place retires them.
    pub fn admit(
        attachment: NativeAttachment,
        policy: Option<PolicySource>,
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
        } = self;
        let NativeReads {
            events,
            queue,
            cancels,
            btw_prompt,
            restored,
            resources,
            shares,
            permissions,
            tab_reports,
            goal,
            autopilot,
            runtimes,
            mcp,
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
            queue: queue.clone(),
            sent: None,
        };
        let encoder = Arc::new(
            NativeEncoder::new(Arc::new(JoinedSections {
                queue,
                cancels,
                btw_prompt,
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
            }),
        );
        let (requests, incoming) = flume::unbounded();
        let (replies, answered) = flume::unbounded();
        let refusals = replies.clone();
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
                if let Err(message) = admitted(policy.as_ref(), &permissions) {
                    let _ = refusals.send(WireReply {
                        op: request.op,
                        result: Err(WireControlError::Refused { message }),
                    });
                } else if requests.send(request).is_err() {
                    return;
                }
            }
        };
        let writing = async {
            let mut subscription = events.subscribe_remote(LINK_EVENT_BUDGET, encoder.clone());
            let mut snapshot = Some(subscription.snapshot.clone());
            let mut watch = GoalWatch::default();
            let mut task_wakes = tasks.wakes();
            let queue_wakes = listings.wakes();
            loop {
                let frames = if let Some(snapshot) = snapshot.take() {
                    // Taken before the snapshot reads them, so a change made in between still
                    // goes out after it.
                    watch.changed(goals.reads());
                    tasks.watch.forget();
                    automations.snapshot_taken();
                    peer.snapshot_taken();
                    listings.sent = None;
                    transcripts.snapshot_taken();
                    buffers.snapshot_taken(snapshot.sequence);
                    encoder
                        .snapshot_frame(&snapshot)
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
                        async { Downstream::Event(subscription.recv_async().await) },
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
                            if answers_queue(&reply) {
                                listings.sent = None;
                            }
                            Ok(vec![WireChannelFrame::Reply(reply)])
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
            }
        };
        future::zip(future::or(reading, writing), rpc.serve(incoming, replies)).await;
    }
}

enum Downstream<E, R> {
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
    queue: SessionQueue,
    cancels: Arc<RunCancels>,
    btw_prompt: SharedBtwPrompt,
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
            queue: &self.queue,
            cancels: &self.cancels,
            effective_model: &self.shares.effective_model_slot.load(),
            execution_mode: &self.shares.execution_mode.load(),
            btw_prompt: &self.btw_prompt.load(),
            peer: &self.shares.peer,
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

/// The session's queue, which a link sends again each time its revision moved.
struct Listings {
    queue: SessionQueue,
    /// The revision the link sent last, `None` when it owes the client a listing.
    sent: Option<u64>,
}

impl Listings {
    /// Wakes once at first, then after each move of the queue's revision.
    fn wakes(&self) -> Receiver<()> {
        let revision = self.queue.sender().revision();
        let (wake, wakes) = flume::bounded(1);
        smol::spawn(async move {
            loop {
                let seen = revision.get();
                if wake.send_async(()).await.is_err() {
                    return;
                }
                revision.moved_from(seen).await;
            }
        })
        .detach();
        wakes
    }

    /// The queue frame, when the link owes one or the revision moved since it sent one.
    fn frame(&mut self, encoder: &NativeEncoder) -> io::Result<Option<WireChannelFrame>> {
        let listing = self.queue.listing();
        if self.sent == Some(listing.revision) {
            return Ok(None);
        }
        self.sent = Some(listing.revision);
        let json = serde_json::to_vec(&listing.project())?;
        raw(encoder.fit(json)?).map(|frame| Some(WireChannelFrame::Queue(frame)))
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use serde_json::json;
    use test_case::test_case;

    use caudra_agent::native::NATIVE_CHANNEL_FRAME_BYTES;

    use super::{WireChannelFrame, read_frame, write_frame};
    use crate::native::WireRequest;

    const UNKNOWN: &str = "teleport";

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
