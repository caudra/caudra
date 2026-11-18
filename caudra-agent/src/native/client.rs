//! A front end's copy of a session its host runs, kept over a native channel: a hub of its
//! own that republishes the host's events, reversed, at the host's boundaries, and the shares a
//! tab reads beside it. Whatever a frame names but does not carry, a held value, a frame sent
//! by reference or the transcript a snapshot names, the copy reads through a [`HeldReader`]
//! before it takes the frame.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use arc_swap::{ArcSwap, ArcSwapOption};
use caudra_config::ProfileToolPolicy;
use caudra_providers::model::Model;
use caudra_providers::{HistoryItem, Message, RequestOptions};
use caudra_storage::id::SessionId;
use caudra_workflow::WorkflowState;
use futures_lite::future::Boxed;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::warn;

use super::automations::CopiedAutomations;
use super::buffer::{BufferHost, CopiedBuffers};
use super::event::WireEvent;
use super::frame::{NativeDecoder, NativeError};
use super::goal::WireGoalSections;
use super::host::{WireHostSections, WireModelRoute, WireTranscriptChunk, WireTranscriptRef};
use super::mcp::CopiedMcp;
use super::payload::{WireLarge, WireSelectedMode, WireValueChunk, WireValueRef};
use super::peer::{CopiedPeer, RemotePeerHost};
use super::queue::CopiedQueue;
use super::report::{
    TabReportChannels, WireAdopted, WireRunStarted, WireTabReport, WireTabReportFrame,
    WireTabSections,
};
use super::snapshot::{WireBoundaryFrame, WireQueueFrame, WireSnapshot, WireTaskQueue};
use super::stream::{FRAME_REF_KEY, MirrorError, StreamFrame, WireFrameRef};
use super::tasks::{RemoteTaskHost, RemoteTasks, WireTaskSections};
use super::unproject::FromWire;
use crate::autopilot::AutopilotHandle;
use crate::headless::SessionShares;
use crate::restart::ReopenedView;
use crate::session::control::QueueListing;
use crate::session::session_queue::SessionQueue;
use crate::session::{
    BtwPrompt, ModelSlot, PlanEntry, SaveResponder, SessionEvents, SessionReadResources,
    SessionResourceSlot, SessionRuntimes, SessionSnapshot, SharedBtwPrompt, ToolsPreviewSource,
};
use crate::task_guidance::TaskGuidanceListing;
use crate::tools::PathLocks;
use crate::types::Envelope;
use crate::{AgentConfig, AgentEvent, AgentMode, GoalHandle, HistorySnapshot};

/// Reads what the host holds for the link a copy is kept over, a chunk at a time: `None` once
/// the host released the value, or rewrote the transcript since the reference was taken.
pub trait HeldReader: Send + Sync {
    fn value(&self, reference: WireValueRef, start: usize) -> Boxed<Option<WireValueChunk>>;

    fn transcript(
        &self,
        reference: WireTranscriptRef,
        start: usize,
    ) -> Boxed<Option<WireTranscriptChunk>>;
}

/// What a tab reads of a copied session that only the host's loop drives, as stand-ins that
/// hold no work: a queue nothing takes from, a side-question prompt that is not ready, an empty
/// tools preview, runtimes that run nothing, and read resources over the copy's transcript.
pub struct StandIns {
    pub queue: SessionQueue,
    pub btw_prompt: SharedBtwPrompt,
    pub tools_preview: Arc<ToolsPreviewSource>,
    pub runtimes: SessionRuntimes,
    pub resources: SessionResourceSlot,
    pub copied: CopiedReads,
}

/// What a copy keeps current of the host's runtimes, which a tab reads in place of the runtimes
/// it has not got.
#[derive(Clone, Default)]
pub struct CopiedReads {
    /// The runs the host's workflow runtime published, `None` while the host runs none.
    pub workflows: Arc<ArcSwapOption<WorkflowState>>,
    /// The host's goal, which the tab shows and never evaluates.
    pub goal: GoalHandle,
    /// The host's autopilot, which the tab shows and never engages, restores or runs.
    pub autopilot: AutopilotHandle,
    /// The host's background tasks and shell commands, `None` while the host runs none.
    pub tasks: Option<RemoteTasks>,
    /// The host's automations, and the events its runtime announced for the tab.
    pub automations: CopiedAutomations,
    /// The host's MCP servers, their prompts and resources, as its link last sent them.
    pub mcp: CopiedMcp,
    /// The host's peer registration, and what became of its group work, as its link sent them.
    pub peer: CopiedPeer,
    /// What the host's reopening found cut off, for the tab to take once.
    pub reopened: CopiedReopened,
    /// The host's queue, with the tab's own edits until the host shows them.
    pub queue: CopiedQueue,
}

/// What the host's reopening found cut off as the copy opened on it, with the saved transcript
/// of each interrupted task, which the tab takes once.
#[derive(Clone, Default)]
pub struct CopiedReopened(Arc<Mutex<Option<TakenReopened>>>);

pub struct TakenReopened {
    pub view: ReopenedView,
    pub transcripts: HashMap<String, Arc<Vec<Message>>>,
}

impl CopiedReopened {
    pub fn take(&self) -> Option<TakenReopened> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// A session as a front end holds it over a native channel.
pub struct SessionCopy {
    events: SessionEvents,
    shares: SessionShares,
    copied: CopiedReads,
    host: WireHostSections,
    tab: WireTabSections,
    /// The host's sequence of the last frame taken, which the next one must follow.
    held: u64,
    decoder: NativeDecoder,
    buffers: CopiedBuffers,
}

impl SessionCopy {
    /// Installs the snapshot frame a channel opens with. The copy shows `model_slot`, the front
    /// end's own model, and its tools write under `path_locks`.
    pub async fn open(
        snapshot: &[u8],
        reader: &dyn HeldReader,
        model_slot: Arc<ArcSwap<ModelSlot>>,
        path_locks: Arc<PathLocks>,
    ) -> Result<Self, NativeError> {
        let WireBoundaryFrame { snapshot } = boundary(snapshot, reader).await?;
        let mut copy = Self {
            events: SessionEvents::new(SessionSnapshot::default()),
            shares: SessionShares::copied(model_slot, path_locks),
            copied: CopiedReads::default(),
            host: snapshot.host.clone(),
            tab: snapshot.tab.clone(),
            held: 0,
            decoder: NativeDecoder::default(),
            buffers: CopiedBuffers::default(),
        };
        copy.install(snapshot, reader, None).await?;
        Ok(copy)
    }

    /// Where the copy republishes the host's events, and where the front end publishes what it
    /// announces in the session's stead.
    pub fn events(&self) -> &SessionEvents {
        &self.events
    }

    pub fn shares(&self) -> &SessionShares {
        &self.shares
    }

    /// What the host read beside its event hub at the last snapshot installed.
    pub fn host(&self) -> &WireHostSections {
        &self.host
    }

    pub fn tab(&self) -> &WireTabSections {
        &self.tab
    }

    /// Stand-ins for the handles only the host's loop drives, for the session `id` names.
    pub fn stand_ins(&self, id: SessionId) -> StandIns {
        let shown = self.shares.model_slot.load();
        StandIns {
            queue: self.copied.queue.shown().clone(),
            btw_prompt: Arc::new(ArcSwap::from_pointee(BtwPrompt {
                provider: Arc::clone(&shown.provider),
                model: shown.model.clone(),
                system: String::new(),
                tools: Value::Null,
                opts: RequestOptions::default(),
                profile: None,
                plan: None,
                revision: 0,
            })),
            tools_preview: Arc::new(ToolsPreviewSource::detached(
                Arc::default(),
                AgentConfig::default(),
                ProfileToolPolicy::default(),
            )),
            runtimes: SessionRuntimes::new(id, PlanEntry::default(), SaveResponder::Subscribers),
            resources: SessionResourceSlot::new(SessionReadResources {
                history: Arc::clone(&self.shares.history),
                answers: Arc::default(),
                background: None,
                workflow: None,
            }),
            copied: self.copied.clone(),
        }
    }

    /// Takes the frame after the last one taken: publishes its event, or installs its boundary.
    pub async fn take(
        &mut self,
        frame: &[u8],
        reader: &dyn HeldReader,
        reports: &TabReportChannels,
    ) -> Result<(), MirrorError> {
        let frame = self.decoder.decode_held(resolve(frame, reader).await?)?;
        let sequence = match &frame {
            StreamFrame::Event(event) => event.sequence,
            StreamFrame::Boundary(boundary) => boundary.snapshot.session.sequence,
        };
        if sequence != self.held + 1 {
            return Err(MirrorError::Gap {
                held: self.held,
                sequence,
            });
        }
        match frame {
            StreamFrame::Boundary(boundary) => {
                self.install(boundary.snapshot, reader, Some(reports))
                    .await?
            }
            StreamFrame::Event(event) => {
                if let Some(mut envelope) = event.envelope {
                    read_values(&mut envelope.event, reader).await?;
                    let envelope = Envelope::from_wire(envelope)?;
                    self.follow_runtimes(&envelope.event);
                    self.buffers.follow(&envelope.event);
                    let _ = self.events.publish(envelope);
                }
                self.held = sequence;
            }
        }
        Ok(())
    }

    /// Takes a report the host's runtime made to the tab, `None` for one the sections the copy
    /// installed already hold.
    pub fn report(&mut self, frame: WireTabReportFrame) -> Option<WireTabReport> {
        if frame.sequence <= self.tab.reports {
            return None;
        }
        self.tab.apply(&frame);
        match &frame.report {
            WireTabReport::RunStarted(WireRunStarted {
                mode: Some(mode), ..
            }) => self.follow_mode(mode),
            WireTabReport::Adopted(WireAdopted { mode, model }) => {
                self.follow_mode(mode);
                self.shares
                    .effective_model_slot
                    .store(Arc::new(self.route(model)));
                self.copied.queue.shown().sender().host_adopted();
            }
            _ => {}
        }
        Some(frame.report)
    }

    /// Shows the host's queue through `queue`, which the channel stamps as it reads, in place
    /// of the one the copy opened with. Before [`Self::stand_ins`].
    pub fn copy_queue(&mut self, queue: CopiedQueue) {
        self.copied.queue = queue;
    }

    /// Reads the host's tasks through `host` from now on, when the host runs any.
    pub fn serve_tasks(&mut self, session: SessionId, host: Arc<dyn RemoteTaskHost>) {
        self.copied.tasks = self
            .host
            .tasks
            .as_ref()
            .map(|tasks| RemoteTasks::new(session, host, WireTaskSections::listed(tasks)));
    }

    /// Keeps what the host's reopening found cut off, as the snapshot the copy opened with
    /// shows it, for the tab to take, with each interrupted task's transcript read through
    /// `transcript`. A transcript the host no longer reads leaves its chat out.
    pub async fn copy_reopened(
        &self,
        transcript: impl Fn(String) -> Boxed<Result<Option<Vec<Message>>, String>>,
    ) -> Result<(), NativeError> {
        let Some(view) = self.host.restored.reopened.clone() else {
            return Ok(());
        };
        let view = ReopenedView::from_wire(view)?;
        let mut transcripts = HashMap::new();
        for chat in &view.chats {
            match transcript(chat.task_id.clone()).await {
                Ok(Some(messages)) => {
                    transcripts.insert(chat.task_id.clone(), Arc::new(messages));
                }
                Ok(None) => {}
                Err(error) => {
                    warn!(task_id = %chat.task_id, %error, "an interrupted task's transcript was not read");
                }
            }
        }
        *self
            .copied
            .reopened
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(TakenReopened { view, transcripts });
        Ok(())
    }

    /// Reads the host's peer registration through `host` from now on.
    pub fn serve_peer(&self, host: Arc<dyn RemotePeerHost>) {
        self.copied.peer.serve(host);
    }

    /// Sends the actions of the live buffers the copy takes from now on to `host`.
    pub fn serve_buffers(&mut self, host: Arc<dyn BufferHost>) {
        self.buffers.serve(host);
    }

    /// Takes a change the host's link sent of a live buffer the copy took, reading a frame sent
    /// by reference first.
    pub async fn buffer(&self, frame: &[u8], reader: &dyn HeldReader) -> Result<(), NativeError> {
        self.buffers
            .apply(serde_json::from_value(resolve(frame, reader).await?)?)
    }

    /// Takes the host's tasks and shell commands as its link sent them since they last changed,
    /// reading a frame sent by reference first.
    pub async fn tasks(&self, frame: &[u8], reader: &dyn HeldReader) -> Result<(), NativeError> {
        let sections = serde_json::from_value(resolve(frame, reader).await?)?;
        if let Some(tasks) = &self.copied.tasks {
            tasks.mirror(sections);
        }
        Ok(())
    }

    /// Takes the host's queue as its link sent it, the `number`th listing the channel read,
    /// reading a frame sent by reference first.
    pub async fn queue(
        &self,
        number: u64,
        frame: &[u8],
        reader: &dyn HeldReader,
    ) -> Result<(), NativeError> {
        let WireQueueFrame { listing, tasks } =
            serde_json::from_value(resolve(frame, reader).await?)?;
        let tasks = tasks
            .map(|tasks| {
                tasks
                    .into_iter()
                    .map(|WireTaskQueue { task_id, listing }| {
                        Ok((task_id, TaskGuidanceListing::from_wire(listing)?))
                    })
                    .collect::<Result<Vec<_>, NativeError>>()
            })
            .transpose()?;
        self.copied
            .queue
            .install(number, QueueListing::from_wire(listing)?, tasks);
        Ok(())
    }

    /// Takes the host's automations as its link sent them since the last frame, reading a frame
    /// sent by reference first.
    pub async fn automations(
        &self,
        frame: &[u8],
        reader: &dyn HeldReader,
    ) -> Result<(), NativeError> {
        let frame = serde_json::from_value(resolve(frame, reader).await?)?;
        self.copied.automations.take(frame);
        Ok(())
    }

    /// Takes the host's MCP servers as its link sent them once they changed, reading a frame
    /// sent by reference first.
    pub async fn mcp(&self, frame: &[u8], reader: &dyn HeldReader) -> Result<(), NativeError> {
        self.copied
            .mcp
            .take(serde_json::from_value(resolve(frame, reader).await?)?)
    }

    /// Takes the host's peer registration and its work outcomes as its link sent them, reading
    /// a frame sent by reference first.
    pub async fn peer(&self, frame: &[u8], reader: &dyn HeldReader) -> Result<(), NativeError> {
        self.copied
            .peer
            .take(serde_json::from_value(resolve(frame, reader).await?)?)
    }

    /// Takes the host's goal and autopilot as its link sent them since the last frame, reading a
    /// frame sent by reference first.
    pub async fn goals(
        &mut self,
        frame: &[u8],
        reader: &dyn HeldReader,
    ) -> Result<(), NativeError> {
        self.mirror_goals(serde_json::from_value(resolve(frame, reader).await?)?)
    }

    fn mirror_goals(&mut self, sections: WireGoalSections) -> Result<(), NativeError> {
        self.host.goal.clone_from(&sections.goal);
        self.host.autopilot.clone_from(&sections.autopilot);
        sections.mirror(&self.copied.goal, &self.copied.autopilot)
    }

    /// Takes the transcript the host announced once it changed: the items the host appended
    /// since the copy's, or the whole transcript once the host rewrote it. A transcript the host
    /// rewrote again while the copy read it leaves the copy's for the announcement that follows.
    pub async fn transcript(
        &mut self,
        reference: WireTranscriptRef,
        reader: &dyn HeldReader,
    ) -> Result<(), NativeError> {
        let held = self.shares.history.load_full();
        if WireTranscriptRef::of(&held) == reference {
            return Ok(());
        }
        let appended = held.epoch == reference.epoch
            && held.rewrite_generation == reference.rewrite_generation
            && held.messages.len() <= reference.length;
        let read = if appended {
            read_transcript_after(reference, held.messages.to_vec(), reader).await
        } else {
            read_transcript(reference, reader).await
        };
        match read {
            Ok(history) => self.shares.history.store(Arc::new(history)),
            Err(NativeError::Rewritten { .. }) => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Installs the snapshot frame a channel resubscribed at once the host cut it, in place of
    /// whatever the copy took: nothing the host published before it arrives again.
    pub async fn resync(
        &mut self,
        snapshot: &[u8],
        reader: &dyn HeldReader,
        reports: &TabReportChannels,
    ) -> Result<(), NativeError> {
        let WireBoundaryFrame { snapshot } = boundary(snapshot, reader).await?;
        self.install(snapshot, reader, Some(reports)).await
    }

    async fn install(
        &mut self,
        snapshot: WireSnapshot,
        reader: &dyn HeldReader,
        reports: Option<&TabReportChannels>,
    ) -> Result<(), NativeError> {
        let WireSnapshot { session, host, tab } = snapshot;
        let history = read_transcript(host.transcript, reader).await?;
        let sequence = session.sequence;
        let session = SessionSnapshot::from_wire(session)?;
        if let Some(reports) = reports {
            reports.restore_run(&session, &tab)?;
        }
        for envelope in session.state.running_buffers.envelopes() {
            self.buffers.follow(&envelope.event);
        }
        let execution_mode = AgentMode::from_wire(host.execution_mode.clone())?;
        self.shares.history.store(Arc::new(history));
        self.shares
            .effective_model_slot
            .store(Arc::new(self.route(&host.effective_model)));
        self.shares.execution_mode.store(Arc::new(execution_mode));
        self.events.install(session, self.held);
        self.held = sequence;
        self.copied
            .workflows
            .store(host.workflows.clone().map(Arc::new));
        self.copied.automations.mirror(host.automations.clone());
        self.mirror_goals(WireGoalSections {
            goal: host.goal.clone(),
            autopilot: host.autopilot.clone(),
        })?;
        self.host = host;
        if tab.reports >= self.tab.reports {
            self.shares.stop_latch.latch(tab.stop_latch.failed);
            self.shares.revert_pending.set(tab.revert_pending);
            self.tab = tab;
        }
        Ok(())
    }

    /// Keeps the host's runtimes as the copy reads them current with `event`.
    fn follow_runtimes(&self, event: &AgentEvent) {
        if let AgentEvent::Workflow(event) = event {
            self.copied.workflows.rcu(|state| {
                state.as_deref().map(|state| {
                    let mut state = state.clone();
                    state.apply(event);
                    Arc::new(state)
                })
            });
        }
    }

    /// Takes `mode` as the one the host's session executes in.
    fn follow_mode(&self, mode: &WireSelectedMode) {
        if let Ok(mode) = AgentMode::from_wire(mode.clone()) {
            self.shares.execution_mode.store(Arc::new(mode));
        }
    }

    /// The model the host's last turn ran on, as the front end's own model names it.
    fn route(&self, route: &WireModelRoute) -> ModelSlot {
        let shown = self.shares.model_slot.load();
        ModelSlot {
            model: shown_model(&route.model, &shown),
            provider: Arc::clone(&shown.provider),
            home: route.home.as_deref().and_then(known_model),
        }
    }
}

fn known_model(spec: &str) -> Option<Model> {
    Model::from_spec(spec)
        .inspect_err(|error| warn!(spec, %error, "the host named a model this build does not know"))
        .ok()
}

/// The model `spec` names, or `shown`'s, the front end's own, when this build does not know it.
pub(super) fn shown_model(spec: &str, shown: &ModelSlot) -> Model {
    known_model(spec).unwrap_or_else(|| shown.model.clone())
}

/// The frame's JSON, read first when the host sent it by reference.
async fn resolve(frame: &[u8], reader: &dyn HeldReader) -> Result<Value, NativeError> {
    let frame: Value = serde_json::from_slice(frame)?;
    if frame.get(FRAME_REF_KEY).is_none() {
        return Ok(frame);
    }
    let WireFrameRef { frame } = serde_json::from_value(frame)?;
    Ok(serde_json::from_str(&read_value(frame, reader).await?)?)
}

async fn boundary(frame: &[u8], reader: &dyn HeldReader) -> Result<WireBoundaryFrame, NativeError> {
    Ok(serde_json::from_value(resolve(frame, reader).await?)?)
}

async fn read_value(
    reference: WireValueRef,
    reader: &dyn HeldReader,
) -> Result<String, NativeError> {
    let mut json = String::with_capacity(reference.length);
    while json.len() < reference.length {
        let chunk = reader
            .value(reference.clone(), json.len())
            .await
            .filter(|chunk| chunk.start == json.len() && !chunk.text.is_empty())
            .ok_or(NativeError::Released { id: reference.id })?;
        json.push_str(&chunk.text);
    }
    Ok(json)
}

impl<T: DeserializeOwned> WireLarge<T> {
    /// The value, reading a referenced one through `reader` first.
    pub async fn read(self, reader: &dyn HeldReader) -> Result<T, NativeError> {
        match self {
            Self::Inline(value) => Ok(value),
            Self::Reference(reference) => {
                Ok(serde_json::from_str(&read_value(reference, reader).await?)?)
            }
        }
    }
}

async fn read_large<T: DeserializeOwned>(
    large: &mut WireLarge<T>,
    reader: &dyn HeldReader,
) -> Result<(), NativeError> {
    if let WireLarge::Reference(reference) = large {
        let json = read_value(reference.clone(), reader).await?;
        *large = WireLarge::Inline(serde_json::from_str(&json)?);
    }
    Ok(())
}

/// Reads each value the host held of `event` rather than send it inline.
async fn read_values(event: &mut WireEvent, reader: &dyn HeldReader) -> Result<(), NativeError> {
    match event {
        WireEvent::ToolDone(done) => match &mut done.model_output {
            Some(output) => read_large(output, reader).await,
            None => Ok(()),
        },
        WireEvent::ToolOutput { content, .. } => read_large(content, reader).await,
        WireEvent::SubagentHistory { messages, .. } => read_large(messages, reader).await,
        _ => Ok(()),
    }
}

async fn read_transcript(
    reference: WireTranscriptRef,
    reader: &dyn HeldReader,
) -> Result<HistorySnapshot, NativeError> {
    read_transcript_after(reference, Vec::with_capacity(reference.length), reader).await
}

/// The transcript `reference` names, read on from the items `messages` holds of it already.
async fn read_transcript_after(
    reference: WireTranscriptRef,
    mut messages: Vec<HistoryItem>,
    reader: &dyn HeldReader,
) -> Result<HistorySnapshot, NativeError> {
    while messages.len() < reference.length {
        let chunk = reader
            .transcript(reference, messages.len())
            .await
            .filter(|chunk| chunk.start == messages.len() && !chunk.items.is_empty())
            .ok_or(NativeError::Rewritten {
                epoch: reference.epoch,
            })?;
        messages.extend(chunk.items);
    }
    Ok(HistorySnapshot {
        epoch: reference.epoch,
        messages: Arc::new(messages),
        rewrite_generation: reference.rewrite_generation,
        archived: Arc::default(),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_automation::event::StartedBy;
    use caudra_providers::{HistoryItem, Message, expand_message};
    use futures_lite::future;
    use test_case::test_case;

    use super::*;
    use crate::SharedHistory;
    use crate::native::event::tests::samples;
    use crate::native::host::TRANSCRIPT_CHUNK_ITEMS;
    use crate::native::payload::WireSelectedMode;
    use crate::native::project::Project;
    use crate::native::report::WireStopLatch;
    use crate::native::snapshot::tests::{host_sections, tab_sections};
    use crate::native::stream::{BoundarySections, NativeEncoder};
    use crate::native::{BufferFeed, RemoteClick};
    use crate::session::{NETWORK_BUDGET_BYTES, RemoteEvent, RemoteSubscription, SessionEvent};
    use crate::tools::NullProvider;
    use crate::types::{AgentEvent, SharedBuf, SnapshotLine};

    const RUN: u64 = 3;
    const BOUNDARY_RUN: u64 = 9;
    const SHOWN_MODEL: &str = "anthropic/claude-test";
    const HOST_MODEL: &str = "anthropic/claude-sonnet-4-5";
    const TRANSCRIPT_ITEMS: usize = 2 * TRANSCRIPT_CHUNK_ITEMS + 5;
    const LARGE_BYTES: usize = 40 * 1024 * 1024;
    const TOOL_ID: &str = "tool-1";
    const SAID: &str = "said locally";
    const DIVERGED: &str = "the copy must hold the session as the host's hub holds it";
    const SHOWN_DIVERGED: &str = "the copy must republish each event as the host published it";
    const SEQUENCE_DIVERGED: &str = "the copy must republish each event at the host's sequence";
    const TRANSCRIPT_DIVERGED: &str = "the copy must hold the transcript the snapshot names";
    const SECTIONS_DIVERGED: &str = "the copy must show the host's model and mode";
    const UNHEARD: &str = "a subscriber that hears boundaries must hear the host's";
    const GUESSED: &str = "a frame after a gap must be refused, never guessed past";
    const RAN_BACK: &str = "a boundary must never run the copy's sequence back";
    const UNREAD: &str = "a value the host held must reach the copy read";
    const HELD_REPORTS: u64 = 2;
    const REPORT_REPEATED: &str = "a copy must hand the tab each report after its snapshot once";
    const LATCH_UNCOPIED: &str = "a copy must refuse runs as the host's stop latch does";
    const RUN_MODE_UNCOPIED: &str = "a copy must execute in the mode its host's run started in";
    const ADOPTION_UNCOPIED: &str =
        "a copy must put in force what its host adopted, and read settled after";
    const CLICKED_ROW: usize = 2;
    const RUNNING_UNCOPIED: &str = "a copy must hold the buffers its snapshot carried";
    const RUNNING_STALE: &str = "a copy must take the updates of a buffer its snapshot carried";
    const RUNNING_UNSERVED: &str =
        "a copy must send the click of a buffer its snapshot carried to its host";
    const RUN_START_LOST: &str =
        "a resync must restore an active run once and never a finished run";

    #[test_case(false, false; "missed_start")]
    #[test_case(false, true; "already_running")]
    #[test_case(true, false; "already_finished")]
    fn a_resync_restores_only_the_active_run(finished: bool, heard: bool) {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        let reports = TabReportChannels::default();
        let starts = reports.run_starts.subscribe();
        let run = WireRunStarted {
            run_id: RUN,
            running_for: Duration::ZERO,
            automatic: false,
            started_by: Some(StartedBy::User),
            closes_interruption: false,
            task_event_ids: Vec::new(),
            workflow_events: Vec::new(),
            automation_events: Vec::new(),
            mode: Some(AgentMode::Build.project()),
        };
        if heard {
            reports
                .deliver(WireTabReport::RunStarted(run.clone()))
                .unwrap();
            assert_eq!(starts.try_recv().unwrap().run_id, RUN);
        }
        if finished {
            session.publish(
                samples()
                    .into_iter()
                    .find(|event| matches!(event, AgentEvent::Done { .. }))
                    .unwrap(),
            );
        }
        let host = Host {
            history: Arc::clone(&session.link.history),
            large: false,
        };
        let snapshot = WireBoundaryFrame {
            snapshot: WireSnapshot::new(
                &session.hub.snapshot(),
                host.host(),
                WireTabSections {
                    run_started: Some(run),
                    ..host.tab()
                },
            ),
        };
        let frame = serde_json::to_vec(&snapshot).unwrap();
        future::block_on(copy.resync(&frame, &session.link, &reports)).unwrap();
        assert_eq!(
            starts.try_recv().ok().map(|run| run.run_id),
            (!finished && !heard).then_some(RUN),
            "{RUN_START_LOST}"
        );
        future::block_on(copy.resync(&frame, &session.link, &reports)).unwrap();
        assert!(starts.is_empty(), "{RUN_START_LOST}");
    }

    struct Host {
        history: SharedHistory,
        large: bool,
    }

    impl BoundarySections for Host {
        fn host(&self) -> WireHostSections {
            let mut host = host_sections();
            host.transcript = WireTranscriptRef::of(&self.history.load());
            host.effective_model.model = if self.large {
                "x".repeat(LARGE_BYTES)
            } else {
                HOST_MODEL.to_owned()
            };
            host.execution_mode = WireSelectedMode::Plan {
                path: "plan.md".into(),
            };
            host
        }

        fn tab(&self) -> WireTabSections {
            WireTabSections {
                reports: HELD_REPORTS,
                stop_latch: WireStopLatch { failed: true },
                ..tab_sections()
            }
        }
    }

    /// The host's half of a link, which the copy reads what it holds through.
    struct Link {
        encoder: Arc<NativeEncoder>,
        history: SharedHistory,
        released: bool,
    }

    impl HeldReader for Link {
        fn value(&self, reference: WireValueRef, start: usize) -> Boxed<Option<WireValueChunk>> {
            let chunk = (!self.released)
                .then(|| self.encoder.read(&reference, start))
                .flatten();
            Box::pin(async move { chunk })
        }

        fn transcript(
            &self,
            reference: WireTranscriptRef,
            start: usize,
        ) -> Boxed<Option<WireTranscriptChunk>> {
            let chunk = reference.read(&self.history.load(), start);
            Box::pin(async move { chunk })
        }
    }

    struct Session {
        hub: SessionEvents,
        remote: RemoteSubscription,
        link: Link,
    }

    impl Session {
        fn new(large: bool) -> Self {
            let history = SharedHistory::new(ArcSwap::from_pointee(transcript(TRANSCRIPT_ITEMS)));
            let encoder = Arc::new(NativeEncoder::new(Arc::new(Host {
                history: Arc::clone(&history),
                large,
            })));
            let hub = SessionEvents::new(SessionSnapshot {
                first_run_id: RUN,
                run_id: RUN,
                ..SessionSnapshot::default()
            });
            let remote = hub.subscribe_remote(NETWORK_BUDGET_BYTES, Arc::clone(&encoder) as _);
            Self {
                hub,
                remote,
                link: Link {
                    encoder,
                    history,
                    released: false,
                },
            }
        }

        fn open(&self) -> Result<SessionCopy, NativeError> {
            let snapshot = self
                .link
                .encoder
                .snapshot_frame(&self.remote.snapshot)
                .unwrap();
            future::block_on(SessionCopy::open(
                &snapshot,
                &self.link,
                shown(),
                PathLocks::fresh(),
            ))
        }

        fn publish(&self, event: AgentEvent) {
            self.hub.publish(envelope(event)).unwrap();
        }

        /// Every frame the link holds, as the host wrote them.
        fn frames(&self) -> Vec<Vec<u8>> {
            let mut frames = Vec::new();
            while let Ok(RemoteEvent::Envelope(frame)) = self.remote.try_recv() {
                frames.push(frame.bytes.to_vec());
            }
            frames
        }

        fn take_all(&self, copy: &mut SessionCopy) -> Result<(), MirrorError> {
            for frame in self.frames() {
                future::block_on(copy.take(&frame, &self.link, &TabReportChannels::default()))?;
            }
            Ok(())
        }
    }

    fn shown() -> Arc<ArcSwap<ModelSlot>> {
        Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: Model::from_spec(SHOWN_MODEL).unwrap(),
            provider: Arc::new(NullProvider),
            home: None,
        }))
    }

    fn transcript(items: usize) -> HistorySnapshot {
        HistorySnapshot::new((0..items).map(|index| item(&index.to_string())).collect())
    }

    fn item(text: &str) -> HistoryItem {
        expand_message(&Message::user(text.to_owned()), None).remove(0)
    }

    fn envelope(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id: RUN,
            workflow: None,
            task: None,
        }
    }

    fn session_json(snapshot: &SessionSnapshot) -> Value {
        serde_json::to_value(snapshot.project()).unwrap()
    }

    fn history_json(history: &HistorySnapshot) -> Value {
        serde_json::to_value((
            history.epoch,
            history.rewrite_generation,
            history.messages.as_ref(),
        ))
        .unwrap()
    }

    #[test]
    fn every_event_reaches_the_copy_as_the_host_published_it() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        let shown = copy.events().subscribe_envelopes();
        let published: Vec<Envelope> = samples().into_iter().map(envelope).collect();
        for envelope in &published {
            session.hub.publish(envelope.clone()).unwrap();
        }
        session.take_all(&mut copy).unwrap();
        let mut sequences = Vec::new();
        let mut heard = Vec::new();
        while let Ok(event) = shown.try_recv_sequenced() {
            sequences.push(event.sequence);
            heard.push(serde_json::to_value(event.envelope.project()).unwrap());
        }
        let expected: Vec<Value> = published
            .iter()
            .map(|envelope| serde_json::to_value(envelope.project()).unwrap())
            .collect();
        assert_eq!(heard, expected, "{SHOWN_DIVERGED}");
        assert_eq!(
            sequences,
            (1..=published.len() as u64).collect::<Vec<_>>(),
            "{SEQUENCE_DIVERGED}"
        );
        assert_eq!(
            session_json(&copy.events().snapshot()),
            session_json(&session.hub.snapshot()),
            "{DIVERGED}"
        );
    }

    #[test]
    fn a_copy_takes_each_report_after_its_snapshot_once_and_latches_as_its_host() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        let latched = copy.shares().stop_latch.refusal().is_some();
        let mut report = |sequence| {
            copy.report(WireTabReportFrame {
                sequence,
                report: WireTabReport::StopLatch(WireStopLatch { failed: false }),
            })
            .is_some()
        };

        let taken = [
            report(HELD_REPORTS),
            report(HELD_REPORTS + 1),
            report(HELD_REPORTS + 1),
        ];

        assert!(latched, "{LATCH_UNCOPIED}");
        assert_eq!(taken, [false, true, false], "{REPORT_REPEATED}");
    }

    #[test]
    fn a_run_start_moves_the_copy_to_the_mode_the_run_executes_in() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        copy.report(WireTabReportFrame {
            sequence: HELD_REPORTS + 1,
            report: WireTabReport::RunStarted(WireRunStarted {
                run_id: RUN,
                running_for: Duration::ZERO,
                automatic: false,
                started_by: None,
                closes_interruption: false,
                task_event_ids: Vec::new(),
                workflow_events: Vec::new(),
                automation_events: Vec::new(),
                mode: Some(WireSelectedMode::Build),
            }),
        });
        assert_eq!(
            copy.shares().execution_mode.load().project(),
            WireSelectedMode::Build,
            "{RUN_MODE_UNCOPIED}"
        );
    }

    #[test]
    fn an_adoption_moves_the_copy_to_what_its_host_put_in_force_and_settles_it() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        let queue = copy.copied.queue.shown().sender().clone();
        queue.await_host_adoption();

        copy.report(WireTabReportFrame {
            sequence: HELD_REPORTS + 1,
            report: WireTabReport::Adopted(WireAdopted {
                mode: WireSelectedMode::Build,
                model: WireModelRoute {
                    model: SHOWN_MODEL.into(),
                    home: None,
                },
            }),
        });

        assert_eq!(
            (
                copy.shares().execution_mode.load().project(),
                copy.shares().effective_model_slot.load().model.spec(),
                queue.adoption_pending(),
            ),
            (WireSelectedMode::Build, SHOWN_MODEL.to_owned(), false),
            "{ADOPTION_UNCOPIED}"
        );
    }

    #[test]
    fn opening_installs_the_snapshot_transcript_and_sections() {
        let session = Session::new(false);
        session.publish(AgentEvent::TextDelta { text: SAID.into() });
        let session = Session {
            remote: session
                .hub
                .subscribe_remote(NETWORK_BUDGET_BYTES, Arc::clone(&session.link.encoder) as _),
            ..session
        };
        let copy = session.open().unwrap();
        assert_eq!(
            session_json(&copy.events().snapshot()),
            session_json(&session.hub.snapshot()),
            "{DIVERGED}"
        );
        assert_eq!(
            history_json(&copy.shares().history.load()),
            history_json(&session.link.history.load()),
            "{TRANSCRIPT_DIVERGED}"
        );
        assert_eq!(
            (
                copy.shares().effective_model_slot.load().model.spec(),
                copy.shares().execution_mode.load().project()
            ),
            (
                HOST_MODEL.to_owned(),
                WireSelectedMode::Plan {
                    path: "plan.md".into()
                }
            ),
            "{SECTIONS_DIVERGED}"
        );
    }

    #[test]
    fn a_boundary_installs_the_hosts_snapshot_and_transcript() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        let mut heard = copy.events().subscribe();
        copy.events().hear_boundaries(&mut heard);
        session
            .link
            .history
            .store(Arc::new(transcript(TRANSCRIPT_CHUNK_ITEMS + 1)));
        session.hub.reset(None, BOUNDARY_RUN, 1);
        session.take_all(&mut copy).unwrap();
        assert_eq!(
            session_json(&copy.events().snapshot()),
            session_json(&session.hub.snapshot()),
            "{DIVERGED}"
        );
        assert_eq!(
            history_json(&copy.shares().history.load()),
            history_json(&session.link.history.load()),
            "{TRANSCRIPT_DIVERGED}"
        );
        assert!(
            matches!(heard.try_recv_event(), Ok(SessionEvent::Boundary(snapshot)) if snapshot.first_run_id == BOUNDARY_RUN),
            "{UNHEARD}"
        );
    }

    /// The transcript the host announces once a run appended to it, or once it rewrote it
    /// whole, is the one the copy holds after.
    #[test_case(false; "appended")]
    #[test_case(true; "rewritten")]
    fn an_announced_transcript_reaches_the_copy(rewritten: bool) {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        let held = session.link.history.load_full();
        let messages = if rewritten {
            (0..=TRANSCRIPT_ITEMS).map(|_| item(SAID)).collect()
        } else {
            let mut messages = held.messages.to_vec();
            messages.push(item(SAID));
            messages
        };
        session.link.history.store(Arc::new(HistorySnapshot {
            epoch: held.epoch,
            messages: Arc::new(messages),
            rewrite_generation: held.rewrite_generation + u64::from(rewritten),
            archived: Arc::clone(&held.archived),
        }));

        let announced = WireTranscriptRef::of(&session.link.history.load());
        future::block_on(copy.transcript(announced, &session.link)).unwrap();

        assert_eq!(
            history_json(&copy.shares().history.load()),
            history_json(&session.link.history.load()),
            "{TRANSCRIPT_DIVERGED}"
        );
    }

    #[test]
    fn a_gap_is_refused_never_guessed_past() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        session.publish(AgentEvent::TextDelta { text: SAID.into() });
        session.publish(AgentEvent::TextDelta { text: SAID.into() });
        let frames = session.frames();
        let taken =
            future::block_on(copy.take(&frames[1], &session.link, &TabReportChannels::default()));
        assert!(
            matches!(
                taken,
                Err(MirrorError::Gap {
                    held: 0,
                    sequence: 2
                })
            ),
            "{GUESSED}"
        );
    }

    #[test]
    fn what_the_front_end_publishes_never_runs_the_sequence_back() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        copy.events()
            .publish(envelope(AgentEvent::TextDelta { text: SAID.into() }))
            .unwrap();
        copy.events()
            .publish(envelope(AgentEvent::TextDelta { text: SAID.into() }))
            .unwrap();
        let published = copy.events().snapshot().sequence;
        session.hub.reset(None, BOUNDARY_RUN, 1);
        session.publish(AgentEvent::TextDelta { text: SAID.into() });
        session.take_all(&mut copy).unwrap();
        assert_eq!(
            copy.events().snapshot().sequence,
            published + 2,
            "{RAN_BACK}"
        );
    }

    #[test]
    fn a_value_the_host_held_reaches_the_copy_read() {
        let session = Session::new(false);
        let mut copy = session.open().unwrap();
        let shown = copy.events().subscribe_envelopes();
        let content = "y".repeat(LARGE_BYTES);
        session.publish(AgentEvent::ToolOutput {
            id: TOOL_ID.into(),
            content: content.clone(),
        });
        session.take_all(&mut copy).unwrap();
        assert!(
            matches!(shown.try_recv().map(|envelope| envelope.event), Ok(AgentEvent::ToolOutput { content: read, .. }) if read == content),
            "{UNREAD}"
        );
    }

    #[test]
    fn a_snapshot_sent_by_reference_is_read() {
        let session = Session::new(true);
        let copy = session.open().unwrap();
        assert_eq!(
            copy.host().effective_model.model.len(),
            LARGE_BYTES,
            "{UNREAD}"
        );
    }

    #[test_case(false ; "a_released_value")]
    #[test_case(true ; "a_rewritten_transcript")]
    fn what_the_host_no_longer_holds_fails_the_frame(rewritten: bool) {
        let mut session = Session::new(false);
        let mut copy = session.open().unwrap();
        if rewritten {
            session.hub.reset(None, BOUNDARY_RUN, 1);
            session.link.history = Arc::new(ArcSwap::from_pointee(HistorySnapshot {
                epoch: 1,
                ..transcript(0)
            }));
        } else {
            session.publish(AgentEvent::ToolOutput {
                id: TOOL_ID.into(),
                content: "y".repeat(LARGE_BYTES),
            });
            session.link.released = true;
        }
        let taken = session.take_all(&mut copy);
        assert!(
            match taken {
                Err(MirrorError::Native(NativeError::Released { .. })) => !rewritten,
                Err(MirrorError::Native(NativeError::Rewritten { .. })) => rewritten,
                _ => false,
            },
            "{taken:?}"
        );
    }

    #[derive(Default)]
    struct Clicks(Mutex<Vec<(u64, usize)>>);

    impl BufferHost for Clicks {
        fn act(&self, buffer_id: u64, _: &str, row: usize) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((buffer_id, row));
        }
    }

    /// FU-ATTACHBUFFERS: a copy opened while a buffer runs holds a copy of it, which takes the
    /// buffer's later updates and sends its click to the host that serves the copy, as a copy
    /// taken from the buffer's event does.
    #[test]
    fn a_copy_opened_while_a_buffer_runs_follows_it() {
        let session = Session::new(false);
        let buffer = Arc::new(SharedBuf::new());
        buffer.set_click(Arc::new(()));
        session.publish(AgentEvent::LiveToolBuf {
            id: TOOL_ID.into(),
            body: Arc::clone(&buffer),
        });
        let snapshot = session
            .link
            .encoder
            .snapshot_frame(&session.hub.snapshot())
            .unwrap();
        let mut copy = future::block_on(SessionCopy::open(
            &snapshot,
            &session.link,
            shown(),
            PathLocks::fresh(),
        ))
        .unwrap();
        let clicks = Arc::new(Clicks::default());
        copy.serve_buffers(Arc::clone(&clicks) as Arc<dyn BufferHost>);
        let mut feed = BufferFeed::resume(Arc::clone(&buffer), &buffer.project());

        buffer.append(SnapshotLine::plain(SAID.into()));
        let update = serde_json::to_vec(&feed.update().expect("the buffer moved")).unwrap();
        future::block_on(copy.buffer(&update, &session.link)).unwrap();
        let copied = copy
            .events()
            .snapshot()
            .state
            .running_buffers
            .envelopes()
            .find_map(|envelope| match envelope.event {
                AgentEvent::LiveToolBuf { body, .. } => Some(body),
                _ => None,
            })
            .expect(RUNNING_UNCOPIED);
        let clicked = copied
            .click()
            .and_then(|click| click.downcast::<RemoteClick>().ok())
            .is_some_and(|click| click.click(CLICKED_ROW));

        assert_eq!(copied.id(), buffer.id(), "{RUNNING_UNCOPIED}");
        assert_eq!(
            *copied.state().lines,
            *buffer.state().lines,
            "{RUNNING_STALE}"
        );
        assert!(clicked, "{RUNNING_UNSERVED}");
        assert_eq!(
            *clicks.0.lock().unwrap_or_else(PoisonError::into_inner),
            [(buffer.id(), CLICKED_ROW)],
            "{RUNNING_UNSERVED}"
        );
    }
}
