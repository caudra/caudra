//! The cheap, cloneable face of a session's workflow runtime: requests go
//! over a channel and answer asynchronously; the read model is a lock-free
//! swap the UI and the `workflow` tool can load on every frame.

use std::sync::{Arc, OnceLock};

use super::settled::SettledRuns;
use super::state::Published;
use crate::background::{BackgroundTasks, SessionWork};
use crate::background_reminder::{RuntimeHealth, RuntimeSnapshot};
use crate::remote_project_context::RemoteProjectContext;
use arc_swap::ArcSwap;
use caudra_providers::WorkflowEventOrigin;
use caudra_workflow::{RunStatus, WorkflowError, WorkflowRequest, WorkflowResponse, WorkflowState};
use caudra_workspace::WorkspaceSession;
use futures_lite::future::{self, Boxed};
use workcell_js_runtime::PhaseSink;

const INVALID_RECEIPT_RESPONSE: &str = "invalid workflow receipt response";

pub struct WorkspaceRebind {
    pub workspace: WorkspaceSession,
    pub context: Arc<RemoteProjectContext>,
    pub cwd: String,
}

pub(crate) enum RuntimeRequest {
    BindBackground(BackgroundTasks),
    ReceivedCompletion(WorkflowEventOrigin),
    Workflow(WorkflowRequest, Option<u64>, Progress),
    #[cfg(debug_assertions)]
    Park(flume::Sender<()>, flume::Receiver<()>),
    Suspend(Arc<()>),
    Rebind(Arc<()>, WorkspaceRebind),
    Commit(Arc<()>),
    Release(Arc<()>),
}

/// Where a request reports what the runtime is doing while it prepares a script.
pub type Progress = Arc<dyn PhaseSink>;

/// Keeps the session's record from now on, and resolves once it is stored, or with why it
/// could not be: a run's row refers to the session's.
pub type KeepRecord = Arc<dyn Fn() -> Boxed<Result<(), String>> + Send + Sync>;

pub(crate) type Reply = flume::Sender<Result<WorkflowResponse, WorkflowError>>;
pub(crate) type RequestSender = flume::Sender<(RuntimeRequest, Reply)>;

pub struct WorkflowTransition {
    handle: WorkflowHandle,
    token: Arc<()>,
}

impl WorkflowTransition {
    /// Whether this holds `handle`'s runtime still.
    pub(crate) fn holds(&self, handle: &WorkflowHandle) -> bool {
        self.handle.requests.same_channel(&handle.requests)
    }

    pub async fn commit(self) -> Result<(), WorkflowError> {
        self.handle
            .send(RuntimeRequest::Commit(Arc::clone(&self.token)))
            .await
            .map(|_| ())
    }
    pub async fn rebind(&self, workspace: WorkspaceRebind) -> Result<(), WorkflowError> {
        self.handle
            .send(RuntimeRequest::Rebind(Arc::clone(&self.token), workspace))
            .await
            .map(|_| ())
    }
}

impl Drop for WorkflowTransition {
    fn drop(&mut self) {
        let (reply, _) = flume::bounded(1);
        let _ = self
            .handle
            .requests
            .try_send((RuntimeRequest::Release(Arc::clone(&self.token)), reply));
    }
}

#[derive(Clone)]
pub struct WorkflowHandle {
    requests: RequestSender,
    /// Disconnects once the runtime's task is gone, which leaves its queued requests unanswered.
    runtime_alive: flume::Receiver<()>,
    published: Published,
    pub(super) background: Arc<OnceLock<BackgroundTasks>>,
    pub(super) health: Arc<ArcSwap<RuntimeHealth>>,
    pub(super) keep_record: Option<KeepRecord>,
}

impl WorkflowHandle {
    pub(super) fn new(
        requests: RequestSender,
        runtime_alive: flume::Receiver<()>,
        published: Published,
    ) -> Self {
        Self {
            requests,
            runtime_alive,
            published,
            background: Arc::new(OnceLock::new()),
            health: Arc::new(ArcSwap::from_pointee(RuntimeHealth::Current)),
            keep_record: None,
        }
    }

    /// A handle whose runtime is `answer`, for testing callers in isolation.
    #[cfg(test)]
    pub(crate) fn scripted(
        answer: impl Fn(WorkflowRequest) -> Result<WorkflowResponse, WorkflowError> + Send + 'static,
    ) -> Self {
        let (requests, inbox) = flume::unbounded::<(RuntimeRequest, Reply)>();
        let (alive, runtime_alive) = flume::bounded(0);
        smol::spawn(async move {
            let _alive = alive;
            while let Ok((request, reply)) = inbox.recv_async().await {
                let result = match request {
                    RuntimeRequest::Workflow(request, ..) => answer(request),
                    _ => Ok(WorkflowResponse::Ack),
                };
                let _ = reply.send(result);
            }
        })
        .detach();
        Self::new(
            requests,
            runtime_alive,
            Published::new(WorkflowState::default()),
        )
    }

    /// A handle whose runtime died without closing, so it answers every request
    /// `Unavailable`.
    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        let (requests, _) = flume::unbounded::<(RuntimeRequest, Reply)>();
        let (_, runtime_alive) = flume::bounded(0);
        Self::new(
            requests,
            runtime_alive,
            Published::new(WorkflowState::default()),
        )
    }

    /// `Unavailable` once the runtime has shut down or died.
    pub async fn request(
        &self,
        request: WorkflowRequest,
    ) -> Result<WorkflowResponse, WorkflowError> {
        self.request_with_progress(request, caudra_workflow::silent())
            .await
    }

    /// [`Self::request`], telling `progress` the runtime's phases while it
    /// checks or prepares a script. A start keeps the session's record first,
    /// in the caller's task, so the runtime never waits on the session.
    pub async fn request_with_progress(
        &self,
        request: WorkflowRequest,
        progress: Progress,
    ) -> Result<WorkflowResponse, WorkflowError> {
        if let (WorkflowRequest::Start(_), Some(keep_record)) = (&request, &self.keep_record) {
            keep_record().await.map_err(WorkflowError::Storage)?;
        }
        let generation = if matches!(
            request,
            WorkflowRequest::Start(_) | WorkflowRequest::Resume { .. }
        ) {
            self.background.get().map(BackgroundTasks::generation)
        } else {
            None
        };
        self.send(RuntimeRequest::Workflow(request, generation, progress))
            .await
    }

    /// Holds the runtime on `release` once it took this request, telling `entered` it did, so
    /// a test can keep every request behind it waiting.
    #[cfg(debug_assertions)]
    pub async fn park(
        &self,
        entered: flume::Sender<()>,
        release: flume::Receiver<()>,
    ) -> Result<WorkflowResponse, WorkflowError> {
        self.send(RuntimeRequest::Park(entered, release)).await
    }

    pub async fn suspend(&self) -> Result<WorkflowTransition, WorkflowError> {
        let transition = WorkflowTransition {
            handle: self.clone(),
            token: Arc::new(()),
        };
        self.send(RuntimeRequest::Suspend(Arc::clone(&transition.token)))
            .await?;
        Ok(transition)
    }

    pub async fn bind_background(&self, background: BackgroundTasks) -> Result<(), WorkflowError> {
        self.send(RuntimeRequest::BindBackground(background))
            .await
            .map(|_| ())
    }

    pub async fn received_completion(
        &self,
        origin: WorkflowEventOrigin,
    ) -> Result<bool, WorkflowError> {
        match self
            .send(RuntimeRequest::ReceivedCompletion(origin))
            .await?
        {
            WorkflowResponse::Acked(received) => Ok(received),
            _ => Err(WorkflowError::Internal(INVALID_RECEIPT_RESPONSE.into())),
        }
    }

    async fn send(&self, request: RuntimeRequest) -> Result<WorkflowResponse, WorkflowError> {
        let (reply, answer) = flume::bounded(1);
        self.requests
            .send_async((request, reply))
            .await
            .map_err(|_| WorkflowError::Unavailable)?;
        let answered = async { answer.recv_async().await.ok() };
        let abandoned = async {
            let _ = self.runtime_alive.recv_async().await;
            answer.try_recv().ok()
        };
        future::or(answered, abandoned)
            .await
            .ok_or(WorkflowError::Unavailable)?
    }

    /// Whether the runtime shut down, which interrupted every run it still had.
    pub fn closed(&self) -> bool {
        **self.health.load() == RuntimeHealth::Closed
    }

    pub fn state(&self) -> Arc<WorkflowState> {
        self.published.state.load_full()
    }

    /// The runs that settle from now on, until the runtime shuts down.
    pub fn observe_settled(&self) -> SettledRuns {
        self.published.observe_settled()
    }

    pub(crate) fn reminder_snapshot(&self) -> RuntimeSnapshot {
        let state = self.state();
        let mut health = self.health.load().as_ref().clone();
        if self.requests.is_disconnected() && health != RuntimeHealth::Closed {
            health = RuntimeHealth::Unavailable;
        }
        let mut snapshot = RuntimeSnapshot::new(health, !state.runs.is_empty());
        for run in state
            .runs
            .iter()
            .filter(|run| run.status == RunStatus::Active)
        {
            snapshot.add(
                "workflow",
                &run.run_id,
                "running",
                &run.workflow_name,
                run.phase.as_deref(),
            );
        }
        snapshot
    }

    /// Runs whose script is executing right now.
    pub fn active_count(&self) -> usize {
        self.published.state.load().active_count()
    }

    /// `Stopping` alone is not work: a suspended runtime has already joined
    /// its runs, and one shutting down keeps each run active until it ends.
    pub(crate) fn work(&self) -> SessionWork {
        let state = self.published.state.load();
        let health = self.health.load();
        SessionWork {
            running: state.runs.iter().any(|run| run.status == RunStatus::Active),
            active: false,
            undelivered: state.runs.iter().any(|run| run.outbox_pending),
            unavailable: **health == RuntimeHealth::Unavailable
                || (self.requests.is_disconnected() && **health != RuntimeHealth::Closed),
        }
    }

    /// Runs whose latest state nobody has acknowledged yet.
    pub fn pending_completions(&self) -> usize {
        self.published
            .state
            .load()
            .runs
            .iter()
            .filter(|run| run.outbox_pending)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::{Published, RuntimeRequest, WorkflowHandle};
    use crate::background_reminder::RuntimeHealth;
    use caudra_workflow::WorkflowState;
    use std::sync::Arc;

    #[test]
    fn read_only_health_distinguishes_closed_and_disconnected() {
        let (requests, received) = flume::unbounded();
        let (_alive, runtime_alive) = flume::bounded(0);
        let handle = WorkflowHandle::new(
            requests,
            runtime_alive,
            Published::new(WorkflowState::default()),
        );
        assert_eq!(handle.reminder_snapshot().health, RuntimeHealth::Current);
        handle.health.store(Arc::new(RuntimeHealth::Stopping));
        assert_eq!(handle.reminder_snapshot().health, RuntimeHealth::Stopping);
        assert!(received.is_empty());
        drop(received);
        assert_eq!(
            handle.reminder_snapshot().health,
            RuntimeHealth::Unavailable
        );
        handle.health.store(Arc::new(RuntimeHealth::Closed));
        assert_eq!(handle.reminder_snapshot().health, RuntimeHealth::Closed);
    }

    #[test]
    fn cancelling_suspend_releases_only_its_own_reservation() {
        smol::block_on(async {
            let (requests, received) = flume::unbounded();
            let (_alive, runtime_alive) = flume::bounded(0);
            let handle = WorkflowHandle::new(
                requests,
                runtime_alive,
                Published::new(WorkflowState::default()),
            );
            let mut suspend = Box::pin(handle.suspend());
            assert!(
                futures_lite::future::poll_once(&mut suspend)
                    .await
                    .is_none()
            );
            let (RuntimeRequest::Suspend(token), _) = received.recv().unwrap() else {
                panic!("suspend request");
            };
            drop(suspend);
            let (RuntimeRequest::Release(released), _) = received.recv().unwrap() else {
                panic!("release request");
            };
            assert!(Arc::ptr_eq(&token, &released));
        });
    }
}
