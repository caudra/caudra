//! A session's background tasks and shell commands as a remote tab reads them: the sections a
//! link sends each time they changed, and what the host reads of its archive for the tab.

use std::sync::Arc;

use caudra_providers::Message;
use caudra_storage::background::{BackgroundCursor, MAX_HISTORY_PAGE};
use caudra_storage::shell_history::ShellExecutionRecord;
use futures_lite::future;
use serde::{Deserialize, Serialize};

use super::card::WireToolOutput;
use super::client::HeldReader;
use super::frame::NativeError;
use super::message::WireMessage;
use super::payload::{WireLarge, WireSnapshotLine, WireValueRef};
use super::project::Project;
use super::unproject::FromWire;
use crate::background::{
    BackgroundTasks, SessionWork, ShellLive, ShellOutputView, ShellSnapshot, ShellView,
    TaskHistoryPage,
};
use crate::types::{SnapshotLine, TaskCard, ToolOutput};

/// Why the host read no output for a shell command a remote tab named.
pub const UNKNOWN_SHELL: &str = "unknown shell execution";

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
            settling,
            unavailable,
        } = *self;
        WireSessionWork {
            running,
            settling,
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

#[cfg(test)]
mod tests {
    use caudra_storage::StateDir;
    use caudra_storage::background::TaskRecord;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::StoredSession;

    const TASK: &str = "quiet-amber-heron";
    const FIRST: &str = "first-invocation";
    const RUNNING: &str = "running";
    const RESENT: &str = "a watch must send the sections only once they changed";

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
}
