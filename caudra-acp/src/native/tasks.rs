//! What a remote tab asks of its host's task runtime, over the control RPC: a page of the
//! archive, a task's status, an invocation's transcript and a shell command's output, each one
//! query, and every stop and promotion the host runs.

use std::sync::Arc;

use caudra_agent::TaskCard;
use caudra_agent::background::TaskHistoryPage;
use caudra_agent::native::{RemoteTaskHost, ShellOutputRead, read_transcript};
use caudra_agent::session::control::{TaskControl, TaskFuture, TaskOperation, TaskTarget};
use caudra_providers::Message;
use caudra_providers::provider::BoxFuture;
use caudra_storage::background::BackgroundCursor;

use super::answers::{UNEXPECTED_OUTCOME, unexpected};
use super::client::{Reader, Requests};
use super::proxy::task_card;
use super::rpc::{WireOperation, WireOutcome, WireQuery, WireQueryAnswer};

/// The host's task runtime as a remote tab reads and stops it.
pub(super) struct HostTasks {
    requests: Arc<Requests>,
}

impl HostTasks {
    pub(super) fn new(requests: Arc<Requests>) -> Self {
        Self { requests }
    }

    /// The transcript an interrupted task saved before the session's reopening.
    pub(super) fn interrupted_transcript(
        &self,
        task_id: String,
    ) -> BoxFuture<'static, Result<Option<Vec<Message>>, String>> {
        let query = self.query(WireQuery::InterruptedTranscript { task_id });
        Box::pin(async move {
            match query.await? {
                (WireQueryAnswer::TaskTranscript { transcript }, reader) => {
                    read_transcript(transcript, &reader).await.map_err(text)
                }
                (answer, _) => answered(answer),
            }
        })
    }

    /// What the host answers `query`, with what it held of the answer still to read.
    fn query(
        &self,
        query: WireQuery,
    ) -> BoxFuture<'static, Result<(WireQueryAnswer, Reader), String>> {
        let asking = self.requests.submit(WireOperation::Query { query });
        let reader = Reader(Arc::clone(&self.requests));
        Box::pin(async move {
            match asking.map_err(text)?.outcome().await.map_err(text)? {
                WireOutcome::Query { answer, .. } => Ok((*answer, reader)),
                outcome => unexpected(outcome).map_err(text),
            }
        })
    }
}

fn text(error: impl ToString) -> String {
    error.to_string()
}

fn answered<T>(answer: WireQueryAnswer) -> Result<T, String> {
    tracing::warn!(
        ?answer,
        "a native host answered a task read with another read's answer"
    );
    Err(UNEXPECTED_OUTCOME.to_owned())
}

impl TaskControl for HostTasks {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        let asking = self.requests.submit(WireOperation::Task {
            target: target.into(),
            operation: operation.into(),
        });
        Box::pin(async move { task_card(asking?.outcome().await?) })
    }
}

impl RemoteTaskHost for HostTasks {
    fn page(
        &self,
        before: Option<BackgroundCursor>,
    ) -> BoxFuture<'static, Result<TaskHistoryPage, String>> {
        let query = self.query(WireQuery::TaskHistory { before });
        Box::pin(async move {
            match query.await? {
                (WireQueryAnswer::TaskHistory { page }, reader) => {
                    page.read(&reader).await.map_err(text)
                }
                (answer, _) => answered(answer),
            }
        })
    }

    fn status(&self, task_id: String) -> BoxFuture<'static, Result<TaskCard, String>> {
        let query = self.query(WireQuery::TaskStatus { id: task_id });
        Box::pin(async move {
            match query.await? {
                (WireQueryAnswer::TaskStatus { card }, _) => Ok(*card),
                (answer, _) => answered(answer),
            }
        })
    }

    fn transcript(
        &self,
        invocation_id: String,
    ) -> BoxFuture<'static, Result<Option<Vec<Message>>, String>> {
        let query = self.query(WireQuery::TaskTranscript {
            invocation: invocation_id,
        });
        Box::pin(async move {
            match query.await? {
                (WireQueryAnswer::TaskTranscript { transcript }, reader) => {
                    read_transcript(transcript, &reader).await.map_err(text)
                }
                (answer, _) => answered(answer),
            }
        })
    }

    fn shell_output(
        &self,
        execution_id: String,
    ) -> BoxFuture<'static, Result<ShellOutputRead, String>> {
        let query = self.query(WireQuery::ShellOutput { execution_id });
        Box::pin(async move {
            match query.await? {
                (WireQueryAnswer::ShellOutput { output }, reader) => {
                    output.read(&reader).await.map_err(text)
                }
                (answer, _) => answered(answer),
            }
        })
    }

    fn stop_shell(&self, execution_id: String) -> BoxFuture<'static, Result<(), String>> {
        let asking = self
            .requests
            .submit(WireOperation::ShellStop { execution_id });
        Box::pin(async move {
            match asking.map_err(text)?.outcome().await.map_err(text)? {
                WireOutcome::Done => Ok(()),
                outcome => unexpected(outcome).map_err(text),
            }
        })
    }
}
