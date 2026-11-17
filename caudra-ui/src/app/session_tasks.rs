//! The session's background tasks as a tab reads them: its own runtime in place, or a remote
//! tab's copy of its host's, whose archive, output and stops only the host answers.

use std::sync::Arc;

use caudra_agent::background::{
    BackgroundTasks, SessionWork, ShellSnapshot, TaskHistoryPage, TaskSnapshot,
};
use caudra_agent::native::{RemoteTasks, TaskArchive};
use caudra_agent::session::control::{TaskControl, TaskFuture, TaskOperation, TaskTarget};
use caudra_agent::{Envelope, TaskCard};
use caudra_providers::Message;
use caudra_storage::background::BackgroundCursor;
use caudra_storage::id::SessionId;
use futures_lite::future::Boxed;

use super::App;

/// A tab's view of the tasks its session runs.
#[derive(Clone, Copy)]
pub(crate) enum SessionTasks<'a> {
    Local(&'a BackgroundTasks),
    Remote(&'a RemoteTasks),
}

impl SessionTasks<'_> {
    pub(crate) fn session_id(self) -> SessionId {
        match self {
            Self::Local(tasks) => tasks.session_id(),
            Self::Remote(tasks) => tasks.session_id(),
        }
    }

    pub(crate) fn generation(self) -> u64 {
        match self {
            Self::Local(tasks) => tasks.generation(),
            Self::Remote(tasks) => tasks.generation(),
        }
    }

    pub(crate) fn snapshot(self) -> Arc<TaskSnapshot> {
        match self {
            Self::Local(tasks) => tasks.snapshot(),
            Self::Remote(tasks) => tasks.snapshot(),
        }
    }

    pub(crate) fn list(self) -> Vec<TaskCard> {
        self.snapshot().cards().to_vec()
    }

    pub(crate) fn active_count(self) -> usize {
        match self {
            Self::Local(tasks) => tasks.active_count(),
            Self::Remote(tasks) => tasks.active_count(),
        }
    }

    pub(crate) fn work(self) -> SessionWork {
        match self {
            Self::Local(tasks) => tasks.work(),
            Self::Remote(tasks) => tasks.work(),
        }
    }

    pub(crate) fn resident_status(self, task_id: &str) -> Option<TaskCard> {
        match self {
            Self::Local(tasks) => tasks.resident_status(task_id),
            Self::Remote(tasks) => tasks.resident_status(task_id),
        }
    }

    pub(crate) fn resident_invocation_status(
        self,
        task_id: &str,
        invocation_id: &str,
    ) -> Option<TaskCard> {
        match self {
            Self::Local(tasks) => tasks.resident_invocation_status(task_id, invocation_id),
            Self::Remote(tasks) => tasks.resident_invocation_status(task_id, invocation_id),
        }
    }

    pub(crate) fn owns_event(self, envelope: &Envelope) -> bool {
        match self {
            Self::Local(tasks) => tasks.owns_event(envelope),
            Self::Remote(tasks) => tasks.owns_event(envelope),
        }
    }

    pub(crate) fn event_is_current(self, envelope: &Envelope) -> bool {
        match self {
            Self::Local(tasks) => tasks.event_is_current(envelope),
            Self::Remote(tasks) => tasks.event_is_current(envelope),
        }
    }

    pub(crate) fn task_control(self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        match self {
            Self::Local(tasks) => tasks.task_control(target, operation),
            Self::Remote(tasks) => tasks.host().task_control(target, operation),
        }
    }

    pub(crate) fn shells_snapshot(self) -> Arc<ShellSnapshot> {
        match self {
            Self::Local(tasks) => tasks.shells().snapshot(),
            Self::Remote(tasks) => tasks.shells_snapshot(),
        }
    }

    /// Loads what the runtime kept of a settled command's output.
    pub(crate) fn load_output(self, execution_id: &str) {
        match self {
            Self::Local(tasks) => tasks.shells().load_output(execution_id),
            Self::Remote(tasks) => tasks.load_output(execution_id),
        }
    }

    /// Reads a running command's latest lines, which a local runtime streams already.
    pub(crate) fn follow_output(self, execution_id: &str) {
        if let Self::Remote(tasks) = self {
            tasks.follow_output(execution_id);
        }
    }

    pub(crate) fn history_page(
        self,
        before: Option<BackgroundCursor>,
    ) -> Boxed<Result<TaskHistoryPage, String>> {
        match self {
            Self::Local(tasks) => {
                let tasks = tasks.clone();
                Box::pin(async move { TaskArchive(&tasks).page(before).await })
            }
            Self::Remote(tasks) => tasks.host().page(before),
        }
    }

    pub(crate) fn status(self, task_id: String) -> Boxed<Result<TaskCard, String>> {
        match self {
            Self::Local(tasks) => {
                let tasks = tasks.clone();
                Box::pin(async move { TaskArchive(&tasks).status(&task_id).await })
            }
            Self::Remote(tasks) => tasks.host().status(task_id),
        }
    }

    /// The transcript `invocation_id` last saved.
    pub(crate) fn transcript(
        self,
        invocation_id: String,
    ) -> Boxed<Result<Option<Vec<Message>>, String>> {
        match self {
            Self::Local(tasks) => {
                let tasks = tasks.clone();
                Box::pin(async move { TaskArchive(&tasks).transcript(&invocation_id).await })
            }
            Self::Remote(tasks) => tasks.host().transcript(invocation_id),
        }
    }
}

/// [`SessionTasks`] held past the borrow of the app, for a job that reads them later.
#[derive(Clone)]
pub(crate) enum TaskRuntime {
    Local(BackgroundTasks),
    Remote(RemoteTasks),
}

impl TaskRuntime {
    pub(crate) fn view(&self) -> SessionTasks<'_> {
        match self {
            Self::Local(tasks) => SessionTasks::Local(tasks),
            Self::Remote(tasks) => SessionTasks::Remote(tasks),
        }
    }

    pub(crate) fn listen(&self) -> impl Future<Output = ()> + Send + use<> {
        match self {
            Self::Local(tasks) => tasks.listen(),
            Self::Remote(tasks) => tasks.listen(),
        }
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(tasks), Self::Local(other)) => tasks.same_runtime(other),
            (Self::Remote(tasks), Self::Remote(other)) => tasks.same_copy(other),
            _ => false,
        }
    }
}

impl SessionTasks<'_> {
    pub(crate) fn held(self) -> TaskRuntime {
        match self {
            Self::Local(tasks) => TaskRuntime::Local(tasks.clone()),
            Self::Remote(tasks) => TaskRuntime::Remote(tasks.clone()),
        }
    }
}

impl App {
    /// The session's tasks as this tab reads them, `None` while its session runs none.
    pub(crate) fn session_tasks(&self) -> Option<SessionTasks<'_>> {
        match (&self.background, &self.remote_tasks) {
            (Some(tasks), _) => Some(SessionTasks::Local(tasks)),
            (None, Some(tasks)) => Some(SessionTasks::Remote(tasks)),
            (None, None) => None,
        }
    }
}
