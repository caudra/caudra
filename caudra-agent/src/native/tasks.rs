//! A session's background tasks and shell commands as a remote tab reads them: the sections a
//! link sends each time they changed, what the host reads of its archive for the tab, and the
//! copy the tab reads in place of the host's runtime. The tab never runs a task or a command:
//! every stop goes to the host, and the host's answer is the only outcome the tab shows.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use arc_swap::ArcSwap;
use caudra_providers::Message;
use caudra_storage::background::{BackgroundCursor, JobKind, MAX_HISTORY_PAGE};
use caudra_storage::id::SessionId;
use caudra_storage::shell_history::ShellExecutionRecord;
use event_listener::{Event, EventListener};
use futures_lite::future::{self, Boxed};
use serde::{Deserialize, Serialize};

use super::card::WireToolOutput;
use super::client::HeldReader;
use super::frame::NativeError;
use super::host::WireTasks;
use super::message::WireMessage;
use super::payload::{WireLarge, WireSnapshotLine, WireValueRef};
use super::project::Project;
use super::unproject::FromWire;
use crate::background::{
    BackgroundTasks, SessionWork, ShellLive, ShellOutputView, ShellSnapshot, ShellView,
    TaskHistoryPage, TaskSnapshot, asks_a_person, closes_own_ask,
};
use crate::session::control::TaskControl;
use crate::types::{
    BACKGROUND_EVENT_RUN_ID, Envelope, SharedBuf, SnapshotLine, TaskCard, ToolOutput,
};

/// Why the host read no output for a shell command a remote tab named.
pub const UNKNOWN_SHELL: &str = "unknown shell execution";
const CANCELLING: &str = "cancelling";

/// Whether the session's tasks run, settle, or stopped for good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSessionWork {
    pub running: bool,
    pub settling: bool,
    pub unavailable: bool,
}

impl Project for SessionWork {
    type Wire = WireSessionWork;

    fn project(&self) -> WireSessionWork {
        let Self {
            running,
            active,
            undelivered,
            unavailable,
        } = *self;
        WireSessionWork {
            running,
            settling: active || undelivered,
            unavailable,
        }
    }
}

/// What the host holds of a shell command's output, which a remote tab reads on demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireShellKept {
    /// Still being written.
    Live,
    /// Settled, and readable from the host.
    Stored,
    /// Nothing was kept, or what was kept no longer reads.
    Missing,
}

/// One shell command as the host's tracker shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireShellView {
    pub record: ShellExecutionRecord,
    pub output: WireShellKept,
    pub history_error: Option<String>,
}

impl Project for ShellView {
    type Wire = WireShellView;

    fn project(&self) -> WireShellView {
        WireShellView {
            record: self.record.clone(),
            output: match self.output {
                ShellOutputView::Live(_) => WireShellKept::Live,
                ShellOutputView::Stored | ShellOutputView::Loading | ShellOutputView::Kept(_) => {
                    WireShellKept::Stored
                }
                ShellOutputView::Missing => WireShellKept::Missing,
            },
            history_error: self.history_error.clone(),
        }
    }
}

/// The session's background tasks and shell commands as they stand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireTaskSections {
    pub revision: u64,
    pub generation: u64,
    pub active: usize,
    pub work: WireSessionWork,
    /// The latest card of every task, running work first.
    pub cards: Vec<TaskCard>,
    /// Every invocation the runtime holds, oldest first.
    pub resident: Vec<TaskCard>,
    /// Active commands oldest first, then settled ones newest first.
    pub shells: Vec<WireShellView>,
    /// The invocations of background shell jobs whose output is live.
    pub shell_jobs: Vec<String>,
}

impl WireTaskSections {
    /// The tasks a snapshot lists, until the link sends the sections in full.
    pub fn listed(tasks: &WireTasks) -> Self {
        Self {
            revision: tasks.revision,
            generation: 0,
            active: 0,
            work: SessionWork::default().project(),
            cards: tasks.cards.clone(),
            resident: Vec::new(),
            shells: Vec::new(),
            shell_jobs: Vec::new(),
        }
    }

    pub fn of(tasks: &BackgroundTasks) -> Self {
        let snapshot = tasks.snapshot();
        let shells = tasks.shells().snapshot();
        Self {
            revision: snapshot.revision(),
            generation: tasks.generation(),
            active: tasks.active_count(),
            work: tasks.work().project(),
            cards: snapshot.cards().to_vec(),
            resident: tasks.resident_cards(),
            shells: shells
                .executions
                .iter()
                .map(|view| view.project())
                .collect(),
            shell_jobs: shells.jobs.keys().cloned().collect(),
        }
    }
}

/// What a link last sent of a session's tasks, so it sends them again only once they changed.
#[derive(Default)]
pub struct TaskWatch(Option<TaskMark>);

struct TaskMark {
    counts: (u64, u64, usize, SessionWork),
    shells: Arc<ShellSnapshot>,
}

impl TaskMark {
    fn of(tasks: &BackgroundTasks) -> Self {
        Self {
            counts: (
                tasks.snapshot().revision(),
                tasks.generation(),
                tasks.active_count(),
                tasks.work(),
            ),
            shells: tasks.shells().snapshot(),
        }
    }

    fn same(&self, other: &Self) -> bool {
        self.counts == other.counts && Arc::ptr_eq(&self.shells, &other.shells)
    }
}

impl TaskWatch {
    /// The sections, when they changed since the watch last saw them. What changes while they
    /// are read goes out on the next call.
    pub fn changed(&mut self, tasks: &BackgroundTasks) -> Option<WireTaskSections> {
        let mark = TaskMark::of(tasks);
        if self.0.as_ref().is_some_and(|seen| seen.same(&mark)) {
            return None;
        }
        self.0 = Some(mark);
        Some(WireTaskSections::of(tasks))
    }

    /// Sends the sections again on the next call, as a client that installed a snapshot needs.
    pub fn forget(&mut self) {
        self.0 = None;
    }
}

/// Resolves once `tasks` or their shell commands may have changed.
pub fn task_change(tasks: &BackgroundTasks) -> impl Future<Output = ()> + use<> {
    future::or(tasks.listen(), tasks.shells().listen())
}

/// A page of the host's task archive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireTaskPage {
    pub tasks: WireLarge<Vec<TaskCard>>,
    pub next: Option<BackgroundCursor>,
}

/// A shell command's output as the host read it for a remote tab.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireShellOutput {
    Live {
        lines: WireLarge<Vec<WireSnapshotLine>>,
    },
    Kept {
        output: Box<WireLarge<WireToolOutput>>,
    },
    Missing,
}

/// Two outputs are equal when they go out as the same JSON.
impl PartialEq for WireShellOutput {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_value(self).ok() == serde_json::to_value(other).ok()
    }
}

impl WireTaskPage {
    pub fn of(page: TaskHistoryPage) -> Self {
        Self {
            tasks: WireLarge::Inline(page.tasks),
            next: page.next,
        }
    }

    /// Sends the page's cards by reference when inline they would take the answer over the cap.
    pub fn fit(&mut self, hold: impl FnOnce(String) -> WireValueRef) -> serde_json::Result<()> {
        self.tasks.fit(hold)
    }

    pub async fn read(self, reader: &dyn HeldReader) -> Result<TaskHistoryPage, NativeError> {
        Ok(TaskHistoryPage {
            tasks: self.tasks.read(reader).await?,
            next: self.next,
        })
    }
}

/// What a shell command's output read as on the host.
pub enum ShellOutputRead {
    Live(Vec<SnapshotLine>),
    Kept(Arc<ToolOutput>),
    Missing,
}

impl WireShellOutput {
    pub fn of(read: &ShellOutputRead) -> Self {
        match read {
            ShellOutputRead::Live(lines) => Self::Live {
                lines: WireLarge::Inline(lines.project()),
            },
            ShellOutputRead::Kept(output) => Self::Kept {
                output: Box::new(WireLarge::Inline(output.project())),
            },
            ShellOutputRead::Missing => Self::Missing,
        }
    }

    /// Sends the output by reference when inline it would take the answer over the cap.
    pub fn fit(&mut self, hold: impl FnOnce(String) -> WireValueRef) -> serde_json::Result<()> {
        match self {
            Self::Live { lines } => lines.fit(hold),
            Self::Kept { output } => output.fit(hold),
            Self::Missing => Ok(()),
        }
    }

    pub async fn read(self, reader: &dyn HeldReader) -> Result<ShellOutputRead, NativeError> {
        Ok(match self {
            Self::Live { lines } => {
                ShellOutputRead::Live(FromWire::from_wire(lines.read(reader).await?)?)
            }
            Self::Kept { output } => {
                ShellOutputRead::Kept(Arc::new(ToolOutput::from_wire(output.read(reader).await?)?))
            }
            Self::Missing => ShellOutputRead::Missing,
        })
    }
}

/// The transcript an invocation last saved, as the host sends it.
pub fn wire_transcript(messages: Option<Vec<Message>>) -> Option<WireLarge<Vec<WireMessage>>> {
    messages.map(|messages| WireLarge::Inline(messages.project()))
}

pub async fn read_transcript(
    transcript: Option<WireLarge<Vec<WireMessage>>>,
    reader: &dyn HeldReader,
) -> Result<Option<Vec<Message>>, NativeError> {
    match transcript {
        Some(transcript) => Ok(Some(FromWire::from_wire(transcript.read(reader).await?)?)),
        None => Ok(None),
    }
}

/// What the host reads of its task archive for a remote tab, as the tab reads it of its own.
pub struct TaskArchive<'a>(pub &'a BackgroundTasks);

impl TaskArchive<'_> {
    pub async fn page(&self, before: Option<BackgroundCursor>) -> Result<TaskHistoryPage, String> {
        self.0.history_page(before, MAX_HISTORY_PAGE).await
    }

    pub async fn status(&self, task_id: &str) -> Result<TaskCard, String> {
        self.0.status_async(task_id).await
    }

    pub async fn transcript(&self, invocation_id: &str) -> Result<Option<Vec<Message>>, String> {
        self.0.record_invocation(invocation_id).await?;
        self.0.transcript(invocation_id).await
    }

    /// A command's live lines, what the host kept of a settled one, or a background shell
    /// job's live lines under its invocation.
    pub async fn shell_output(&self, execution_id: &str) -> Result<ShellOutputRead, String> {
        let shells = self.0.shells();
        let snapshot = shells.snapshot();
        let live = |live: &ShellLive| {
            ShellOutputRead::Live(live.lines().map(|lines| lines.to_vec()).unwrap_or_default())
        };
        let Some(view) = snapshot
            .executions
            .iter()
            .find(|view| view.record.execution_id == execution_id)
        else {
            return snapshot
                .jobs
                .get(execution_id)
                .map(live)
                .ok_or_else(|| UNKNOWN_SHELL.to_owned());
        };
        let output = match &view.output {
            ShellOutputView::Stored | ShellOutputView::Loading => {
                shells.read_kept(execution_id).await
            }
            output => output.clone(),
        };
        Ok(match output {
            ShellOutputView::Live(output) => live(&output),
            ShellOutputView::Kept(output) => ShellOutputRead::Kept(output),
            _ => ShellOutputRead::Missing,
        })
    }
}

/// What a remote tab asks of the host's task runtime: its archive, its commands' output, and
/// the stops and promotions only the host runs.
pub trait RemoteTaskHost: TaskControl {
    fn page(&self, before: Option<BackgroundCursor>) -> Boxed<Result<TaskHistoryPage, String>>;
    fn status(&self, task_id: String) -> Boxed<Result<TaskCard, String>>;
    fn transcript(&self, invocation_id: String) -> Boxed<Result<Option<Vec<Message>>, String>>;
    fn shell_output(&self, execution_id: String) -> Boxed<Result<ShellOutputRead, String>>;
    fn stop_shell(&self, execution_id: String) -> Boxed<Result<(), String>>;
}

/// A remote tab's copy of the host's tasks and shell commands, current with each sections
/// frame. Reads come from the copy, the archive and output from the host.
#[derive(Clone)]
pub struct RemoteTasks(Arc<Remote>);

struct Remote {
    session: SessionId,
    host: Arc<dyn RemoteTaskHost>,
    sections: ArcSwap<Copied>,
    shells: Mutex<ShellCopy>,
    changed: Event,
}

struct Copied {
    snapshot: Arc<TaskSnapshot>,
    sections: WireTaskSections,
}

#[derive(Default)]
struct ShellCopy {
    views: Vec<WireShellView>,
    jobs: Vec<String>,
    outputs: HashMap<String, CopiedOutput>,
    asking: HashSet<String>,
    published: Arc<ShellSnapshot>,
}

#[derive(Clone)]
enum CopiedOutput {
    Live(ShellLive, Arc<SharedBuf>),
    Loading,
    Kept(Arc<ToolOutput>),
    Missing,
}

impl CopiedOutput {
    fn live() -> Self {
        let buffer = Arc::new(SharedBuf::new());
        let live = ShellLive::default();
        live.attach(&buffer);
        Self::Live(live, buffer)
    }
}

impl ShellCopy {
    /// Rebuilds the snapshot from the host's views and what the tab read of their output. A
    /// command that settled on the host is read again, from what the host kept.
    fn publish(&mut self) {
        let mut outputs = HashMap::with_capacity(self.outputs.len());
        let mut executions = Vec::with_capacity(self.views.len());
        for view in &self.views {
            let id = &view.record.execution_id;
            let held = self.outputs.remove(id);
            let output = match (view.output, held) {
                (WireShellKept::Live, Some(live @ CopiedOutput::Live(..))) => live,
                (WireShellKept::Live, _) => CopiedOutput::live(),
                (WireShellKept::Stored, Some(CopiedOutput::Live(..)) | None) => {
                    executions.push(Arc::new(ShellView {
                        record: view.record.clone(),
                        output: ShellOutputView::Stored,
                        history_error: view.history_error.clone(),
                    }));
                    continue;
                }
                (WireShellKept::Stored, Some(read)) => read,
                (WireShellKept::Missing, _) => CopiedOutput::Missing,
            };
            executions.push(Arc::new(ShellView {
                record: view.record.clone(),
                output: match &output {
                    CopiedOutput::Live(live, _) => ShellOutputView::Live(live.clone()),
                    CopiedOutput::Loading => ShellOutputView::Loading,
                    CopiedOutput::Kept(kept) => ShellOutputView::Kept(Arc::clone(kept)),
                    CopiedOutput::Missing => ShellOutputView::Missing,
                },
                history_error: view.history_error.clone(),
            }));
            outputs.insert(id.clone(), output);
        }
        let mut jobs = BTreeMap::new();
        for id in &self.jobs {
            let output = match self.outputs.remove(id) {
                Some(live @ CopiedOutput::Live(..)) => live,
                _ => CopiedOutput::live(),
            };
            if let CopiedOutput::Live(live, _) = &output {
                jobs.insert(id.clone(), live.clone());
            }
            outputs.insert(id.clone(), output);
        }
        self.outputs = outputs;
        self.published = Arc::new(ShellSnapshot { executions, jobs });
    }
}

impl RemoteTasks {
    /// A copy of the session `session` names, whose host answers through `host`, current with
    /// `sections` until the next frame.
    pub fn new(
        session: SessionId,
        host: Arc<dyn RemoteTaskHost>,
        sections: WireTaskSections,
    ) -> Self {
        let tasks = Self(Arc::new(Remote {
            session,
            host,
            sections: ArcSwap::from_pointee(Copied::of(sections.clone())),
            shells: Mutex::default(),
            changed: Event::new(),
        }));
        tasks.mirror(sections);
        tasks
    }

    fn shells_copy(&self) -> MutexGuard<'_, ShellCopy> {
        self.0.shells.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.0.changed.notify(usize::MAX);
    }

    /// Takes the sections the host's link sent.
    pub fn mirror(&self, sections: WireTaskSections) {
        {
            let mut shells = self.shells_copy();
            shells.views.clone_from(&sections.shells);
            shells.jobs.clone_from(&sections.shell_jobs);
            shells.publish();
        }
        self.0.sections.store(Arc::new(Copied::of(sections)));
        self.changed();
    }

    pub fn listen(&self) -> EventListener {
        self.0.changed.listen()
    }

    pub fn same_copy(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn session_id(&self) -> SessionId {
        self.0.session
    }

    pub fn snapshot(&self) -> Arc<TaskSnapshot> {
        Arc::clone(&self.0.sections.load().snapshot)
    }

    pub fn generation(&self) -> u64 {
        self.0.sections.load().sections.generation
    }

    pub fn active_count(&self) -> usize {
        self.0.sections.load().sections.active
    }

    pub fn work(&self) -> SessionWork {
        let WireSessionWork {
            running,
            settling,
            unavailable,
        } = self.0.sections.load().sections.work;
        SessionWork {
            running,
            active: settling,
            undelivered: false,
            unavailable,
        }
    }

    pub fn resident_status(&self, task_id: &str) -> Option<TaskCard> {
        self.0
            .sections
            .load()
            .sections
            .resident
            .iter()
            .rev()
            .find(|card| card.task_id == task_id)
            .cloned()
    }

    pub fn resident_invocation_status(
        &self,
        task_id: &str,
        invocation_id: &str,
    ) -> Option<TaskCard> {
        self.0
            .sections
            .load()
            .sections
            .resident
            .iter()
            .find(|card| card.task_id == task_id && card.invocation_id == invocation_id)
            .cloned()
    }

    pub fn host(&self) -> &Arc<dyn RemoteTaskHost> {
        &self.0.host
    }

    pub fn shells_snapshot(&self) -> Arc<ShellSnapshot> {
        Arc::clone(&self.shells_copy().published)
    }

    /// Whether the host's runtime owns `envelope`'s task event, as far as the copy heard: an
    /// event of a run the copy lists under another invocation or an earlier generation is
    /// stale, and only a run still going may ask a person. A run the copy has yet to hear of is
    /// new, so it owns its events. Any of the session's runs owns the end of its asks.
    pub fn owns_event(&self, envelope: &Envelope) -> bool {
        closes_own_ask(envelope, self.0.session)
            || self.event_run(envelope).is_some_and(|run| {
                !asks_a_person(&envelope.event) || run.is_none_or(|card| self.current(&card))
            })
    }

    /// Whether `envelope`'s run may still ask a person, as far as the copy heard.
    pub fn event_is_current(&self, envelope: &Envelope) -> bool {
        self.event_run(envelope)
            .is_some_and(|run| run.is_none_or(|card| self.current(&card)))
    }

    /// The run the copy lists for `envelope`'s task event, `Some(None)` for one it has yet to
    /// hear of, and `None` for an event no run of this session owns.
    fn event_run(&self, envelope: &Envelope) -> Option<Option<TaskCard>> {
        let origin = envelope.task.as_ref()?;
        if envelope.run_id != BACKGROUND_EVENT_RUN_ID || origin.session_id != self.0.session {
            return None;
        }
        let copied = self.0.sections.load();
        let sections = &copied.sections;
        let latest = sections
            .resident
            .iter()
            .rfind(|card| card.task_id == origin.task_id)
            .or_else(|| copied.snapshot.card(&origin.task_id));
        match latest {
            None => Some(None),
            Some(card)
                if card.invocation_id == origin.invocation_id
                    && card.generation == sections.generation
                    && agent_run_of(card, envelope) =>
            {
                Some(Some(card.clone()))
            }
            Some(_) => None,
        }
    }

    fn current(&self, card: &TaskCard) -> bool {
        card.active() && card.state != CANCELLING && !self.work().unavailable
    }

    /// Reads a settled command's output from the host, once, as a local tab loads what an
    /// earlier runtime kept.
    pub fn load_output(&self, execution_id: &str) {
        let stored = self.shells_snapshot().executions.iter().any(|view| {
            view.record.execution_id == execution_id
                && matches!(view.output, ShellOutputView::Stored)
        });
        if !stored {
            return;
        }
        {
            let mut shells = self.shells_copy();
            shells
                .outputs
                .insert(execution_id.to_owned(), CopiedOutput::Loading);
            shells.publish();
        }
        self.changed();
        self.read_output(execution_id);
    }

    /// Reads a live command's lines from the host, unless a read of them is still out.
    pub fn follow_output(&self, execution_id: &str) {
        let live = self
            .shells_copy()
            .outputs
            .get(execution_id)
            .is_some_and(|output| matches!(output, CopiedOutput::Live(..)));
        if live {
            self.read_output(execution_id);
        }
    }

    fn read_output(&self, execution_id: &str) {
        if !self.shells_copy().asking.insert(execution_id.to_owned()) {
            return;
        }
        let tasks = self.clone();
        let id = execution_id.to_owned();
        let reading = self.0.host.shell_output(id.clone());
        smol::spawn(async move {
            let read = reading.await;
            tasks.took_output(&id, read);
        })
        .detach();
    }

    fn took_output(&self, execution_id: &str, read: Result<ShellOutputRead, String>) {
        {
            let mut shells = self.shells_copy();
            shells.asking.remove(execution_id);
            let held = shells.outputs.get(execution_id).cloned();
            let output = match (held, read) {
                (Some(CopiedOutput::Live(_, buffer)), Ok(ShellOutputRead::Live(lines))) => {
                    buffer.set_lines(lines);
                    None
                }
                (Some(CopiedOutput::Loading), Ok(ShellOutputRead::Kept(output))) => {
                    Some(CopiedOutput::Kept(output))
                }
                (Some(CopiedOutput::Loading), _) => Some(CopiedOutput::Missing),
                _ => None,
            };
            if let Some(output) = output {
                shells.outputs.insert(execution_id.to_owned(), output);
                shells.publish();
            }
        }
        self.changed();
    }
}

impl Copied {
    fn of(sections: WireTaskSections) -> Self {
        Self {
            snapshot: Arc::new(TaskSnapshot::copied(
                sections.revision,
                sections.cards.clone(),
                &sections.resident,
            )),
            sections,
        }
    }
}

/// Whether the child an event of agent run `card` names is that run, as the host's runtime
/// checks its own task events: another child's event never reaches the run's card.
fn agent_run_of(card: &TaskCard, envelope: &Envelope) -> bool {
    card.kind != JobKind::Agent
        || envelope.subagent.as_ref().is_none_or(|child| {
            child.task_id == card.task_id && child.parent_tool_use_id == card.call_id
        })
}
#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_storage::StateDir;
    use caudra_storage::background::TaskRecord;
    use caudra_storage::shell_history::{ShellExecutionOwner, ShellExecutionState};
    use futures_lite::future::{self, Boxed};
    use serde_json::{Value, json};
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StoredSession;
    use crate::session::control::{ControlError, TaskFuture, TaskOperation, TaskTarget};
    use crate::types::{AgentEvent, Answerer, TaskProvenance, TextOutput};

    const TASK: &str = "quiet-amber-heron";
    const REQUEST: &str = "req_asked";
    const FIRST: &str = "first-invocation";
    const NEXT: &str = "next-invocation";
    const RUNNING: &str = "running";
    const LIVE: &str = "live-command";
    const SETTLED: &str = "settled-command";
    const LINE: &str = "compiling";
    const KEPT: &str = "kept output";
    const SETTLE_WITHIN: Duration = Duration::from_secs(5);
    const DIVERGED: &str = "the copy must read the tasks as its host holds them";
    const RESENT: &str = "a watch must send the sections only once they changed";
    const ASKED_TWICE: &str = "a read still out must not be asked again";
    const UNREAD: &str = "the copy must show what the host read";
    const NOT_ASKED: &str = "the fake host answers no stop or kill";
    const SUCCEEDED: &str = "succeeded";
    const OWNED_WRONG: &str = "a copy must own the task events its host's runtime owns";

    fn record(invocation: &str, sequence: u64) -> TaskRecord {
        TaskRecord {
            payload: Default::default(),
            owner: Default::default(),
            created_at: 1,
            updated_at: 1,
            sequence,
            task_id: TASK.into(),
            invocation_id: invocation.into(),
            root_call_id: invocation.into(),
            generation: 1,
            state: RUNNING.into(),
            background: true,
            receipt_accepted: false,
            mode: "build".into(),
            request: json!({"call_id": invocation}),
            outcome: Some(json!({"result": "a long report"})),
            output_ref: None,
            spec: Value::Null,
            events: Vec::new(),
        }
    }

    async fn runtime() -> (TempDir, BackgroundTasks) {
        let temp = tempfile::tempdir().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new("test-model", temp.path().to_str().unwrap());
        session.save(&dir).unwrap();
        let tasks = BackgroundTasks::spawn(dir, session.id).await.unwrap();
        (temp, tasks)
    }

    /// Answers each output read with what `outputs` holds, once `gate` lets it.
    struct FakeHost {
        outputs: HashMap<String, Vec<SnapshotLine>>,
        kept: Arc<ToolOutput>,
        gate: flume::Receiver<()>,
        asked: flume::Sender<String>,
    }

    impl TaskControl for FakeHost {
        fn task_control(&self, _: TaskTarget, _: TaskOperation) -> TaskFuture {
            Box::pin(async { Err(ControlError::Failed(NOT_ASKED.into())) })
        }
    }

    impl RemoteTaskHost for FakeHost {
        fn page(&self, _: Option<BackgroundCursor>) -> Boxed<Result<TaskHistoryPage, String>> {
            Box::pin(async { Err(NOT_ASKED.to_owned()) })
        }

        fn status(&self, _: String) -> Boxed<Result<TaskCard, String>> {
            Box::pin(async { Err(NOT_ASKED.to_owned()) })
        }

        fn transcript(&self, _: String) -> Boxed<Result<Option<Vec<Message>>, String>> {
            Box::pin(async { Err(NOT_ASKED.to_owned()) })
        }

        fn shell_output(&self, execution_id: String) -> Boxed<Result<ShellOutputRead, String>> {
            let _ = self.asked.send(execution_id.clone());
            let read = match self.outputs.get(&execution_id) {
                Some(lines) => ShellOutputRead::Live(lines.clone()),
                None => ShellOutputRead::Kept(Arc::clone(&self.kept)),
            };
            let gate = self.gate.clone();
            Box::pin(async move {
                let _ = gate.recv_async().await;
                Ok(read)
            })
        }

        fn stop_shell(&self, _: String) -> Boxed<Result<(), String>> {
            Box::pin(async { Err(NOT_ASKED.to_owned()) })
        }
    }

    fn shell(execution_id: &str, output: WireShellKept) -> WireShellView {
        WireShellView {
            record: ShellExecutionRecord {
                execution_id: execution_id.into(),
                owner: ShellExecutionOwner::default(),
                call_id: execution_id.into(),
                command: LINE.into(),
                command_truncated: false,
                workdir: String::new(),
                remote: None,
                timeout_ms: None,
                created_at_ms: 1,
                finished_at_ms: None,
                state: ShellExecutionState::Running,
                started: true,
                reason: None,
                eta: None,
            },
            output,
            history_error: None,
        }
    }

    fn sections(shells: Vec<WireShellView>) -> WireTaskSections {
        WireTaskSections {
            revision: 1,
            generation: 1,
            active: 0,
            work: SessionWork::default().project(),
            cards: Vec::new(),
            resident: Vec::new(),
            shells,
            shell_jobs: Vec::new(),
        }
    }

    struct Copy {
        tasks: RemoteTasks,
        gate: flume::Sender<()>,
        asked: flume::Receiver<String>,
    }

    fn copy(shells: Vec<WireShellView>) -> Copy {
        let (gate, opened) = flume::unbounded();
        let (asking, asked) = flume::unbounded();
        let host = FakeHost {
            outputs: HashMap::from([(LIVE.to_owned(), vec![SnapshotLine::plain(LINE.into())])]),
            kept: Arc::new(ToolOutput::Plain(TextOutput::from(KEPT.to_owned()))),
            gate: opened,
            asked: asking,
        };
        Copy {
            tasks: RemoteTasks::new(SessionId::generate(), Arc::new(host), sections(shells)),
            gate,
            asked,
        }
    }

    fn output_of(tasks: &RemoteTasks, execution_id: &str) -> ShellOutputView {
        tasks
            .shells_snapshot()
            .executions
            .iter()
            .find(|view| view.record.execution_id == execution_id)
            .map(|view| view.output.clone())
            .expect(UNREAD)
    }

    /// Whether `reached` holds before [`SETTLE_WITHIN`] passes.
    fn within(mut reached: impl FnMut() -> bool) -> bool {
        smol::block_on(future::or(
            async {
                while !reached() {
                    future::yield_now().await;
                }
                true
            },
            async {
                Timer::after(SETTLE_WITHIN).await;
                false
            },
        ))
    }

    fn live_text(output: &ShellOutputView) -> Option<String> {
        match output {
            ShellOutputView::Live(live) => live
                .lines()
                .and_then(|lines| lines.first().map(|line| line.spans[0].text.clone())),
            _ => None,
        }
    }

    #[test]
    fn a_copy_reads_the_tasks_as_its_host_holds_them() {
        smol::block_on(async {
            let (_temp, host) = runtime().await;
            host.hold_for_test(record(FIRST, 1));
            host.hold_for_test(record(NEXT, 2));
            let copy = copy(Vec::new()).tasks;
            copy.mirror(WireTaskSections::of(&host));

            let (held, copied) = (host.snapshot(), copy.snapshot());
            assert_eq!(copied.revision(), held.revision(), "{DIVERGED}");
            assert_eq!(copied.cards(), held.cards(), "{DIVERGED}");
            assert_eq!(
                copied.resident(TASK, FIRST),
                held.resident(TASK, FIRST),
                "{DIVERGED}"
            );
            assert_eq!(
                copy.resident_status(TASK),
                host.resident_status(TASK),
                "{DIVERGED}"
            );
            assert_eq!(
                copy.resident_invocation_status(TASK, FIRST),
                host.resident_invocation_status(TASK, FIRST),
                "{DIVERGED}"
            );
            assert_eq!(
                (copy.active_count(), copy.generation(), copy.work()),
                (host.active_count(), host.generation(), host.work()),
                "{DIVERGED}"
            );
        });
    }

    /// R-4CTASKARCHIVE: a remote tab takes the task events a tab of the host takes.
    #[test_case(NEXT, report(), false, false, true ; "the_latest_run")]
    #[test_case(FIRST, report(), false, false, false ; "a_run_a_later_one_replaced")]
    #[test_case(NEXT, report(), false, true, false ; "another_sessions_run")]
    #[test_case(NEXT, ask(), false, false, true ; "a_running_run_asking")]
    #[test_case(NEXT, ask(), true, false, false ; "a_settled_run_asking")]
    #[test_case(NEXT, report(), true, false, true ; "a_settled_runs_report")]
    #[test_case(NEXT, answered(), true, false, true ; "a_settled_runs_answered_ask")]
    #[test_case(FIRST, withdrawn(), false, false, true ; "a_replaced_runs_withdrawn_ask")]
    #[test_case(NEXT, answered(), false, true, false ; "another_sessions_answered_ask")]
    fn a_copy_owns_the_task_events_its_host_owns(
        invocation: &str,
        event: AgentEvent,
        settled: bool,
        foreign: bool,
        owned: bool,
    ) {
        smol::block_on(async {
            let (_temp, host) = runtime().await;
            host.hold_for_test(record(FIRST, 1));
            let latest = record(NEXT, 2);
            host.hold_for_test(match settled {
                true => TaskRecord {
                    state: SUCCEEDED.into(),
                    ..latest
                },
                false => latest,
            });
            let copy = RemoteTasks::new(
                host.session_id(),
                Arc::clone(copy(Vec::new()).tasks.host()),
                WireTaskSections::of(&host),
            );
            let envelope = Envelope {
                event,
                subagent: None,
                run_id: BACKGROUND_EVENT_RUN_ID,
                workflow: None,
                task: Some(Arc::new(TaskProvenance {
                    session_id: match foreign {
                        true => SessionId::generate(),
                        false => host.session_id(),
                    },
                    task_id: TASK.into(),
                    invocation_id: invocation.into(),
                })),
            };

            assert_eq!(
                (copy.owns_event(&envelope), host.owns_event(&envelope)),
                (owned, owned),
                "{OWNED_WRONG}"
            );
            assert_eq!(
                copy.event_is_current(&envelope),
                host.event_is_current(&envelope),
                "{OWNED_WRONG}"
            );
        });
    }

    fn report() -> AgentEvent {
        AgentEvent::QueueDrained
    }

    fn ask() -> AgentEvent {
        AgentEvent::AuthRequired {
            request_id: REQUEST.into(),
        }
    }

    fn answered() -> AgentEvent {
        AgentEvent::QuestionResolved {
            request_id: REQUEST.into(),
            by: Answerer::User,
        }
    }

    fn withdrawn() -> AgentEvent {
        AgentEvent::QuestionClosed {
            request_id: REQUEST.into(),
        }
    }

    #[test]
    fn a_watch_sends_the_sections_again_only_once_they_changed() {
        smol::block_on(async {
            let (_temp, host) = runtime().await;
            let mut watch = TaskWatch::default();
            assert!(watch.changed(&host).is_some(), "{RESENT}");
            assert!(watch.changed(&host).is_none(), "{RESENT}");

            host.hold_for_test(record(FIRST, 1));
            let sent = watch.changed(&host).expect(RESENT);
            assert_eq!(sent.cards.len(), 1, "{RESENT}");
            assert!(watch.changed(&host).is_none(), "{RESENT}");

            watch.forget();
            assert!(watch.changed(&host).is_some(), "{RESENT}");
        });
    }

    #[test]
    fn a_live_command_shows_the_lines_its_host_read_one_read_at_a_time() {
        let Copy { tasks, gate, asked } = copy(vec![shell(LIVE, WireShellKept::Live)]);

        tasks.follow_output(LIVE);
        tasks.follow_output(LIVE);
        assert_eq!(asked.try_iter().count(), 1, "{ASKED_TWICE}");
        gate.send(()).unwrap();

        assert!(
            within(|| live_text(&output_of(&tasks, LIVE)).as_deref() == Some(LINE)),
            "{UNREAD}"
        );
        tasks.follow_output(LIVE);
        assert_eq!(asked.try_iter().count(), 1, "{ASKED_TWICE}");
    }

    #[test_case(WireShellKept::Stored, true ; "kept_on_the_host")]
    #[test_case(WireShellKept::Missing, false ; "missing_on_the_host")]
    fn a_settled_command_reads_what_its_host_kept_once(kept: WireShellKept, reads: bool) {
        let Copy { tasks, gate, asked } = copy(vec![shell(SETTLED, kept)]);

        tasks.load_output(SETTLED);
        tasks.load_output(SETTLED);
        assert_eq!(
            asked.try_iter().count(),
            usize::from(reads),
            "{ASKED_TWICE}"
        );
        if !reads {
            assert!(matches!(
                output_of(&tasks, SETTLED),
                ShellOutputView::Missing
            ));
            return;
        }
        assert!(matches!(
            output_of(&tasks, SETTLED),
            ShellOutputView::Loading
        ));
        gate.send(()).unwrap();

        assert!(
            within(|| matches!(output_of(&tasks, SETTLED), ShellOutputView::Kept(_))),
            "{UNREAD}"
        );
    }

    #[test]
    fn a_command_that_settled_on_its_host_is_read_from_what_the_host_kept() {
        let Copy { tasks, gate, .. } = copy(vec![shell(LIVE, WireShellKept::Live)]);
        tasks.follow_output(LIVE);
        gate.send(()).unwrap();
        assert!(within(|| live_text(&output_of(&tasks, LIVE)).is_some()));

        tasks.mirror(sections(vec![shell(LIVE, WireShellKept::Stored)]));

        assert!(
            matches!(output_of(&tasks, LIVE), ShellOutputView::Stored),
            "{UNREAD}"
        );
    }

    const SETTLING_LOST: &str = "a copy must count the work its host still settles as active, \
        so a prompt in plan waits for it there too";

    /// The wire carries `active` and `undelivered` as one `settling`, which a copy reads back as
    /// `active`: it delivers nothing itself, so both are work it waits for.
    #[test_case(SessionWork { active: true, ..SessionWork::default() } ; "active_work")]
    #[test_case(SessionWork { undelivered: true, ..SessionWork::default() } ; "undelivered_results")]
    fn remote_settling_maps_to_active(held: SessionWork) {
        let Copy { tasks, .. } = copy(Vec::new());

        tasks.mirror(WireTaskSections {
            work: held.project(),
            ..sections(Vec::new())
        });

        assert_eq!(
            tasks.work(),
            SessionWork {
                active: true,
                ..SessionWork::default()
            },
            "{SETTLING_LOST}"
        );
    }
}
