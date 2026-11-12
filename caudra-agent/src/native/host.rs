//! The sections of a native snapshot that the host reads from its own handles rather than from
//! the event hub: no event carries them, so a front end reads each again by its revision or
//! epoch, or takes it from the next boundary.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use caudra_automation::snapshot::AutomationState;
use caudra_config::InboundPolicy;
use caudra_providers::HistoryItem;
use caudra_storage::background::{JobKind, JobOwner};
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{PermissionMode, StoredPeerControls};
use caudra_storage::shell_history::ShellExecutionRecord;
use caudra_workflow::WorkflowState;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::automations::automation_section;
use super::frame::NativeError;
use super::goal::{GoalReads, WireAutopilotState, WireGoalSections, WireGoalState};
use super::payload::WireSelectedMode;
use super::project::Project;
use super::unproject::FromWire;
use crate::AgentMode;
use crate::HistorySnapshot;
use crate::background::TaskSnapshot;
use crate::peers::PeerDescriptor;
use crate::restart::{
    DanglingCall, InterruptedCodeRun, InterruptedJob, OwedCodeReport, Reopened, ReopenedView,
    RestoredInterruption, RestoredWork, RunDeadline, StopCause,
};
use crate::session::peer_steward::PeerSlot;
use crate::session::session_queue::SessionQueue;
use crate::session::{
    BtwPrompt, ModelSlot, RunCancels, SelectedMode, SessionReadResources, SessionRuntimes,
};
use crate::types::TaskCard;

/// The most transcript items one chunk carries.
pub const TRANSCRIPT_CHUNK_ITEMS: usize = 64;

impl Project for AgentMode {
    type Wire = WireSelectedMode;

    fn project(&self) -> WireSelectedMode {
        SelectedMode::from(self).project()
    }
}

impl FromWire for AgentMode {
    fn from_wire(wire: WireSelectedMode) -> Result<Self, NativeError> {
        SelectedMode::from_wire(wire).map(Self::from)
    }
}

/// A model route as a front end shows it: the model's spec, and the one the user chose while a
/// spent subscription moved the conversation elsewhere. The provider stays on the host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireModelRoute {
    pub model: String,
    pub home: Option<String>,
}

impl Project for ModelSlot {
    type Wire = WireModelRoute;

    fn project(&self) -> WireModelRoute {
        let Self {
            model,
            provider: _,
            home,
        } = self;
        WireModelRoute {
            model: model.spec(),
            home: home.as_ref().map(|home| home.spec()),
        }
    }
}

wire_struct!(WirePeerDescriptor from PeerDescriptor {
    session_id: CaudraId,
    name: String,
    cwd: PathBuf,
    mode: WireSelectedMode,
    permission_mode: PermissionMode,
    inbound: InboundPolicy,
    blocked: bool,
    busy: bool,
});

/// The session's registration with its peers, and the controls it has or had.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WirePeer {
    pub registration: Option<WirePeerDescriptor>,
    pub controls: Option<StoredPeerControls>,
}

impl Project for PeerSlot {
    type Wire = WirePeer;

    fn project(&self) -> WirePeer {
        WirePeer {
            registration: self.current().map(|peer| peer.descriptor().project()),
            controls: self.controls(),
        }
    }
}

wire_unit_enum!(WireStopCause from StopCause { Crash, Shutdown });

wire_struct!(WireInterruptedJob from InterruptedJob {
    task_id: String,
    invocation_id: String,
    call_id: String,
    kind: JobKind,
    owner: JobOwner,
    background: bool,
    label: String,
    cause: WireStopCause,
    restarts: u32,
    stopped_at: u64,
});

wire_struct!(WireDanglingCall from DanglingCall {
    call_id: String,
    tool: String,
    input: Value,
});

wire_struct!(WireRunDeadline from RunDeadline {
    timeout: Duration,
    at: SystemTime,
});

wire_struct!(WireInterruptedCodeRun from InterruptedCodeRun {
    call_id: String,
    run_id: String,
    refused: Option<String>,
    deadline: Option<WireRunDeadline>,
});

wire_struct!(WireOwedCodeReport from OwedCodeReport {
    run_id: String,
    report: String,
});

/// What a reopened session found cut off. Each interrupted task's transcript stays on the host
/// and is named here by its length, for the front end that takes the work to read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRestoredWork {
    pub jobs: Vec<WireInterruptedJob>,
    pub shells: Vec<ShellExecutionRecord>,
    pub transcript_lengths: BTreeMap<String, usize>,
    pub dangling: BTreeMap<String, Vec<WireDanglingCall>>,
    pub recovered: Vec<String>,
    pub code_runs: Vec<WireInterruptedCodeRun>,
    pub code_reports: Vec<WireOwedCodeReport>,
}

impl Project for RestoredWork {
    type Wire = WireRestoredWork;

    fn project(&self) -> WireRestoredWork {
        let Self {
            jobs,
            shells,
            transcripts,
            dangling,
            recovered,
            code_runs,
            code_reports,
        } = self;
        WireRestoredWork {
            jobs: jobs.project(),
            shells: shells.project(),
            transcript_lengths: transcripts
                .iter()
                .map(|(task_id, messages)| (task_id.clone(), messages.len()))
                .collect(),
            dangling: dangling
                .iter()
                .map(|(task_id, calls)| (task_id.clone(), calls.project()))
                .collect(),
            recovered: recovered.clone(),
            code_runs: code_runs.project(),
            code_reports: code_reports.project(),
        }
    }
}

/// What a tab does with what the session's reopening found cut off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireReopened {
    Told,
    Awaiting,
    Resuming { at_once: bool },
}

impl Project for Reopened {
    type Wire = WireReopened;

    fn project(&self) -> WireReopened {
        match *self {
            Self::Told => WireReopened::Told,
            Self::Awaiting => WireReopened::Awaiting,
            Self::Resuming { at_once } => WireReopened::Resuming { at_once },
        }
    }
}

impl FromWire for Reopened {
    fn from_wire(wire: WireReopened) -> Result<Self, NativeError> {
        Ok(match wire {
            WireReopened::Told => Self::Told,
            WireReopened::Awaiting => Self::Awaiting,
            WireReopened::Resuming { at_once } => Self::Resuming { at_once },
        })
    }
}

/// Where the resume of what the session's reopening found cut off stands, as a joining tab
/// shows it. Each interrupted task's transcript stays on the host, for the tab to read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireReopenedView {
    pub summary: String,
    pub reopened: Option<WireReopened>,
    pub at_once: bool,
    pub chats: Vec<WireInterruptedJob>,
}

impl Project for ReopenedView {
    type Wire = WireReopenedView;

    fn project(&self) -> WireReopenedView {
        let Self {
            summary,
            reopened,
            at_once,
            chats,
        } = self;
        WireReopenedView {
            summary: summary.clone(),
            reopened: reopened.as_ref().map(Project::project),
            at_once: *at_once,
            chats: chats.project(),
        }
    }
}

impl FromWire for ReopenedView {
    fn from_wire(wire: WireReopenedView) -> Result<Self, NativeError> {
        let WireReopenedView {
            summary,
            reopened,
            at_once,
            chats,
        } = wire;
        Ok(Self {
            summary,
            reopened: reopened.map(Reopened::from_wire).transpose()?,
            at_once,
            chats: chats
                .into_iter()
                .map(InterruptedJob::from_wire)
                .collect::<Result<_, _>>()?,
        })
    }
}

/// What a reopened session found cut off and nobody took yet, the calls the main transcript
/// left open, whether the session resumes it on its own, and where its resume stands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRestored {
    pub work: Option<WireRestoredWork>,
    pub dangling: Vec<WireDanglingCall>,
    pub resumes: bool,
    pub reopened: Option<WireReopenedView>,
}

impl Project for RestoredInterruption {
    type Wire = WireRestored;

    fn project(&self) -> WireRestored {
        let (work, dangling) = self.read(|cut_off| match cut_off {
            Some((work, dangling)) => (Some(work.project()), dangling.project()),
            None => (None, Vec::new()),
        });
        WireRestored {
            work,
            dangling,
            resumes: self.session_resumes(),
            reopened: self.view().as_ref().map(Project::project),
        }
    }
}

/// The session's background tasks at `revision`, running work first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireTasks {
    pub revision: u64,
    pub cards: Vec<TaskCard>,
}

impl Project for TaskSnapshot {
    type Wire = WireTasks;

    fn project(&self) -> WireTasks {
        WireTasks {
            revision: self.revision(),
            cards: self.cards().to_vec(),
        }
    }
}

/// The main transcript a snapshot names: its first `length` items under `epoch`, read a chunk
/// at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTranscriptRef {
    pub epoch: u64,
    pub rewrite_generation: u64,
    pub length: usize,
}

/// Up to [`TRANSCRIPT_CHUNK_ITEMS`] transcript items from `start`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireTranscriptChunk {
    pub start: usize,
    pub items: Vec<HistoryItem>,
}

impl WireTranscriptRef {
    pub fn of(history: &HistorySnapshot) -> Self {
        Self {
            epoch: history.epoch,
            rewrite_generation: history.rewrite_generation,
            length: history.messages.len(),
        }
    }

    /// The items from `start` up to this reference's length, or `None` once the transcript was
    /// rewritten, which voids the reference.
    pub fn read(&self, history: &HistorySnapshot, start: usize) -> Option<WireTranscriptChunk> {
        if history.epoch != self.epoch || self.length > history.messages.len() {
            return None;
        }
        let end = self
            .length
            .min(start.saturating_add(TRANSCRIPT_CHUNK_ITEMS));
        Some(WireTranscriptChunk {
            start,
            items: history
                .messages
                .get(start..end)
                .unwrap_or_default()
                .to_vec(),
        })
    }
}

/// What a native snapshot reads from the host besides the event hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireHostSections {
    /// The generation the session's queue holds new prompts under.
    pub queue_generation: u64,
    /// What a task request asked now is fenced by.
    pub task_epoch: u64,
    /// The model the last turn ran on.
    pub effective_model: WireModelRoute,
    /// The mode the last turn ran in.
    pub execution_mode: WireSelectedMode,
    /// Whether the session can answer a side question over its main conversation yet.
    pub btw_ready: bool,
    pub peer: WirePeer,
    pub restored: WireRestored,
    pub tasks: Option<WireTasks>,
    pub workflows: Option<WorkflowState>,
    /// The mirror the session's automation runtime published once it booted.
    pub automations: Option<AutomationState>,
    pub transcript: WireTranscriptRef,
    pub goal: WireGoalState,
    pub autopilot: Option<WireAutopilotState>,
}

/// The host handles a native snapshot reads its [`WireHostSections`] from.
pub struct HostReads<'a> {
    pub queue: &'a SessionQueue,
    pub cancels: &'a RunCancels,
    pub effective_model: &'a ModelSlot,
    pub execution_mode: &'a AgentMode,
    pub btw_prompt: &'a BtwPrompt,
    pub peer: &'a PeerSlot,
    pub restored: &'a RestoredInterruption,
    pub resources: &'a SessionReadResources,
    /// `None` once the session's runtimes stopped.
    pub runtimes: Option<&'a SessionRuntimes>,
    pub goals: GoalReads<'a>,
}

impl HostReads<'_> {
    pub fn sections(&self) -> WireHostSections {
        let Self {
            queue,
            cancels,
            effective_model,
            execution_mode,
            btw_prompt,
            peer,
            restored,
            resources,
            runtimes,
            goals,
        } = self;
        let WireGoalSections { goal, autopilot } = goals.sections();
        WireHostSections {
            queue_generation: queue.generations().current(),
            task_epoch: cancels.task_epoch(),
            effective_model: effective_model.project(),
            execution_mode: execution_mode.project(),
            btw_ready: !btw_prompt.system.is_empty(),
            peer: peer.project(),
            restored: restored.project(),
            tasks: resources
                .background
                .as_ref()
                .map(|background| background.snapshot().project()),
            workflows: resources
                .workflow
                .as_ref()
                .map(|workflow| WorkflowState::clone(&workflow.state())),
            automations: runtimes.and_then(automation_section),
            transcript: WireTranscriptRef::of(&resources.history.load()),
            goal,
            autopilot,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use caudra_providers::{Message, expand_message};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::restart::Interruption;

    const TOOL: &str = "bash";
    const CALL: &str = "call-1";
    const TASK: &str = "task-1";
    const ITEMS: usize = TRANSCRIPT_CHUNK_ITEMS + 3;
    const TAKEN: &str = "a cut-off a front end took must leave the section";
    const READ_TOOK: &str = "projecting a cut-off must leave it for the front end that takes it";
    const PAST_SNAPSHOT: &str = "a transcript ref must read no item appended after its snapshot";
    const STALE_READ: &str = "a rewritten transcript must void the reference to it";
    const OFFERED: &str = "a joining tab must see the resume the session offers";
    const NONE_PENDING: &str = "a tab joining after the resume must see none pending";

    fn item() -> HistoryItem {
        expand_message(&Message::user(TOOL.to_owned()), None).remove(0)
    }

    fn history(items: usize) -> HistorySnapshot {
        HistorySnapshot::new((0..items).map(|_| item()).collect())
    }

    #[test_case(0 => (0, TRANSCRIPT_CHUNK_ITEMS) ; "the_first_chunk")]
    #[test_case(TRANSCRIPT_CHUNK_ITEMS => (TRANSCRIPT_CHUNK_ITEMS, 3) ; "the_last_chunk")]
    #[test_case(ITEMS => (ITEMS, 0) ; "past_the_end")]
    fn a_transcript_ref_reads_its_items_a_chunk_at_a_time(start: usize) -> (usize, usize) {
        let history = history(ITEMS);
        let chunk = WireTranscriptRef::of(&history)
            .read(&history, start)
            .expect("the transcript was not rewritten");
        assert!(
            chunk
                .items
                .iter()
                .zip(&history.messages[start..])
                .all(|(read, held)| read.id == held.id)
        );
        (chunk.start, chunk.items.len())
    }

    #[test]
    fn a_transcript_ref_reads_no_further_than_its_snapshot() {
        let mut history = history(ITEMS);
        let reference = WireTranscriptRef::of(&history);
        Arc::make_mut(&mut history.messages).push(item());

        let last = reference
            .read(&history, TRANSCRIPT_CHUNK_ITEMS)
            .expect("an append keeps the reference");

        assert_eq!(
            last.items.len(),
            ITEMS - TRANSCRIPT_CHUNK_ITEMS,
            "{PAST_SNAPSHOT}"
        );
    }

    #[test]
    fn a_rewritten_transcript_voids_its_ref() {
        let held = history(ITEMS);
        let reference = WireTranscriptRef::of(&held);
        let rewritten = history(ITEMS);
        assert!(reference.read(&rewritten, 0).is_none(), "{STALE_READ}");
    }

    #[test]
    fn restored_work_waits_in_its_section_until_taken() {
        let work = RestoredWork {
            transcripts: HashMap::from([(
                TASK.to_owned(),
                Arc::new(vec![Message::user(TOOL.to_owned())]),
            )]),
            ..RestoredWork::default()
        };
        let open = DanglingCall {
            call_id: CALL.to_owned(),
            tool: TOOL.to_owned(),
            input: json!({}),
        };
        let restored = RestoredInterruption::new(work, vec![open]);

        let waiting = serde_json::to_value(restored.project()).expect("serializes");
        let again = serde_json::to_value(restored.project()).expect("serializes");
        assert_eq!(again, waiting, "{READ_TOOK}");
        assert_eq!(waiting["work"]["transcript_lengths"][TASK], json!(1));
        assert_eq!(waiting["dangling"][0]["call_id"], json!(CALL));

        restored.take();
        let taken = restored.project();
        assert!(taken.work.is_none() && taken.dangling.is_empty(), "{TAKEN}");
    }

    #[test]
    fn a_joining_tab_reads_the_offered_resume_until_a_tab_takes_it() {
        let open = DanglingCall {
            call_id: CALL.to_owned(),
            tool: TOOL.to_owned(),
            input: json!({}),
        };
        let interruption = Interruption::new(RestoredWork::default(), vec![open], None, 0)
            .expect("the main turn was cut off");
        let summary = interruption.summary();
        let restored = RestoredInterruption::default();
        restored.reopen(Reopened::Awaiting, interruption);

        let offered = restored.project().reopened;
        restored.resume().unwrap();
        let resumed = restored.project().reopened;

        assert_eq!(
            offered.map(|view| (view.summary, view.reopened)),
            Some((summary, Some(WireReopened::Awaiting))),
            "{OFFERED}"
        );
        assert_eq!(
            resumed.map(|view| view.reopened),
            Some(None),
            "{NONE_PENDING}"
        );
    }
}
