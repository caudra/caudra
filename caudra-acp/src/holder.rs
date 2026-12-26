use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::background::SessionWork;
use caudra_storage::StateDir;
use caudra_storage::sessions::OpenSession;

use crate::errors::not_served;
use crate::lifecycle::{STOP_WITHIN, StartRequest};
use crate::ownership::SessionOwnership;
use crate::server::{AcpHost, CONNECTION_BUDGET_BYTES, Discovery, Server, SessionSlot};
use crate::session::SessionState;
use crate::{AcpParams, ActivitySink};

const EXPIRY: Duration = Duration::from_secs(30 * 60);

type Publish = Arc<dyn Fn(OpenSession) -> Result<(), String> + Send + Sync>;

/// A shared host dedicated to the first session it opens. `publish` runs in the
/// host loop with the session lease held, before the opener can see success.
pub fn session_holder(
    params: AcpParams,
    storage: StateDir,
    activity: Option<ActivitySink>,
    publish: Publish,
) -> AcpHost {
    AcpHost::start_as(
        params,
        storage,
        Discovery::Live,
        CONNECTION_BUDGET_BYTES,
        STOP_WITHIN,
        activity,
        SessionOwnership::Holder(Holder::new(publish)),
    )
}

#[derive(Debug)]
pub struct HolderStatus {
    pub busy: bool,
    pub viewers: usize,
    /// Clients connected to the host, whether or not they opened its session yet.
    pub connections: usize,
    /// The loop accepted this stop. Await `AcpHost::shutdown` for completion.
    pub stopped: bool,
    /// Continuous time without work or an attached viewer.
    pub idle_for: Duration,
}

pub(crate) struct Holder {
    session: Option<SessionId>,
    pub(crate) publish: Option<Publish>,
    idle: Option<(Instant, Progress)>,
}

/// A whole turn or goal change can fall between two trips through the host loop.
#[derive(Default, PartialEq, Eq)]
struct Progress {
    queue: u64,
    goal: u64,
    saved_run: Option<u64>,
}

impl Holder {
    pub(crate) fn new(publish: Publish) -> Self {
        Self {
            session: None,
            publish: Some(publish),
            idle: None,
        }
    }

    pub(crate) fn permits(&self, sid: &SessionId) -> Result<(), AcpError> {
        if self.session.as_ref().is_some_and(|id| id != sid) {
            return Err(not_served());
        }
        Ok(())
    }

    pub(crate) fn admit(
        &mut self,
        sid: &SessionId,
        request: &StartRequest,
    ) -> Result<(), AcpError> {
        if self.publish.is_none()
            || !matches!(
                request,
                StartRequest::New(_) | StartRequest::Load { .. } | StartRequest::Resume { .. }
            )
        {
            return Err(not_served());
        }
        self.permits(sid)?;
        self.session = Some(sid.clone());
        Ok(())
    }

    fn idle_for(&mut self, now: Instant, progress: Option<Progress>) -> Duration {
        let Some(progress) = progress else {
            self.idle = None;
            return Duration::ZERO;
        };
        if let Some((since, previous)) = &self.idle
            && *previous == progress
        {
            return now.saturating_duration_since(*since);
        }
        self.idle = Some((now, progress));
        Duration::ZERO
    }
}

impl SessionState {
    /// Leaves out a failed background: it takes no more work, and only a new host clears the
    /// failure. Whatever still runs in it counts.
    fn holder_busy(&self) -> bool {
        let handle = self.owner.handle();
        let queue = &handle.queue;
        let work = SessionWork::capture(
            self.owner.background().as_ref(),
            handle.subagent_cancels.active_count(),
        );
        self.busy()
            || self.owner.dispatching()
            || handle.cancels.current().is_some()
            || queue.refusal().is_some()
            || queue.sender().is_processing()
            || !queue.sender().is_empty()
            || !queue.held_prompts().is_empty()
            || handle.answers.has_pending()
            || handle.permissions.pending_count() != 0
            || handle.goal.snapshot().is_some()
            || handle.restored.resume_owed()
            || work.running
            || work.active
            || work.undelivered
    }
}

impl Server {
    pub(crate) fn check_holder(
        &mut self,
        stop: bool,
        unattended: bool,
        now: Instant,
    ) -> Option<HolderStatus> {
        let SessionOwnership::Holder(holder) = &mut self.ownership else {
            return None;
        };
        let slot = self.sessions.values().next();
        let state = match slot {
            Some(SessionSlot::Active(state)) => Some(state.as_ref()),
            _ => None,
        };
        let viewers = state.map_or(0, |state| {
            state.owner.native_viewers()
                + self
                    .connections
                    .keys()
                    .filter(|id| state.outbound.attached(**id))
                    .count()
        });
        let queue = state.map(|state| &state.owner.handle().queue);
        // A native submit and an automatic run pick must not slip between
        // checking the queue and fencing it. Never wait for a pick to finish.
        let stopping = queue.filter(|_| stop && (!unattended || viewers == 0));
        let _admission = stopping.map(|q| q.sender().lock_admission());
        let dispatch = stopping.and_then(|q| q.sender().try_lock_dispatch());
        let busy = self.stopping
            || !self.failed.is_empty()
            || !self.stranded.is_empty()
            || self.connections.iter().any(|(id, connection)| {
                connection.replaying.is_some() || self.model_specs.waits_on(*id)
            })
            || (stopping.is_some() && dispatch.is_none())
            || state.map_or(slot.is_some(), SessionState::holder_busy);
        let progress = (!busy && viewers == 0).then(|| {
            state.map_or_else(Progress::default, |state| {
                let handle = state.owner.handle();
                Progress {
                    queue: handle.queue.sender().revision().get(),
                    goal: handle.goal.revision(),
                    saved_run: *handle.saved_run.lock(),
                }
            })
        });
        let idle_for = holder.idle_for(now, progress);
        let stopped = stop && !busy && (!unattended || idle_for >= EXPIRY);
        if stopped && let Some(queue) = queue {
            queue.fence_for_stop();
        }
        Some(HolderStatus {
            busy,
            viewers,
            connections: self.connections.len(),
            stopped,
            idle_for,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use caudra_agent::CancelToken;
    use caudra_config::limits::{LevelOwner, Refusal};
    use caudra_storage::spaces::GENERAL;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{EXPIRY, Holder};
    use crate::outbound::ConnectionId;
    use crate::ownership::SessionOwnership;
    use crate::test_support::{AgentQueue, TestServer};

    const BACKGROUND_FAILED: &str = "could not save the task";
    const TASK: &str = "task";
    const GOAL: &str = "the build passes";
    const SPACE: &str = "General";

    fn holder() -> TestServer {
        let mut test = TestServer::with_session();
        test.server.ownership = SessionOwnership::Holder(Holder::new(Arc::new(|_| Ok(()))));
        test
    }

    #[test]
    fn a_prompt_waits_on_after_its_sender_leaves() {
        let mut test = holder();
        let _agent = AgentQueue::attach(test.session_mut().owner.handle_mut());
        test.session().owner.answers().withdraw_pending();
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": 1, "method": "session/prompt",
            "params": {"sessionId": test.sid, "prompt": [{"type": "text", "text": GOAL}]}
        }));
        test.session().detach(ConnectionId::TEST);
        let status = test
            .server
            .check_holder(true, false, Instant::now())
            .unwrap();
        assert_eq!(status.viewers, 0);
        assert!(status.busy);
        assert!(!status.stopped);
    }

    #[test]
    fn a_holder_waits_for_answers_tasks_goals_and_held_turns() {
        let mut test = holder();
        let now = Instant::now();
        assert!(test.server.check_holder(true, false, now).unwrap().busy);
        test.session().owner.answers().withdraw_pending();
        let tasks = test.session().owner.handle().subagent_cancels.clone();
        let (trigger, _token) = CancelToken::new();
        let id = TASK.to_owned();
        let slot = tasks.insert(id.clone(), trigger);
        assert!(test.server.check_holder(true, false, now).unwrap().busy);
        tasks.retire(&id, slot);
        let goal = test.session().owner.handle().goal.clone();
        goal.set_pending_kickoff(GOAL).unwrap();
        assert!(test.server.check_holder(true, false, now).unwrap().busy);
        goal.clear();
        let restored = test.session().owner.handle().restored.clone();
        let by = LevelOwner::Space {
            id: GENERAL,
            name: SPACE.into(),
        };
        restored.hold_turn(&Refusal::Paused { by });
        assert!(test.server.check_holder(true, false, now).unwrap().busy);
        restored.hand_over(None);
        let status = test.server.check_holder(true, false, now).unwrap();
        assert!(status.stopped);
        assert!(test.session().owner.handle().queue.stopping());
    }

    #[test_case(false; "nothing_runs")]
    #[test_case(true; "a_subagent_still_runs")]
    fn a_failed_background_holds_its_host_only_while_work_runs(running: bool) {
        let mut test = holder();
        let temp = TempDir::new().unwrap();
        test.session().owner.answers().withdraw_pending();
        test.background_tasks(&test.sid, &temp)
            .fail_for_test(BACKGROUND_FAILED);
        let (trigger, _token) = CancelToken::new();
        if running {
            let tasks = &test.session().owner.handle().subagent_cancels;
            tasks.insert(TASK.to_owned(), trigger);
        }
        let status = test
            .server
            .check_holder(true, false, Instant::now())
            .unwrap();
        assert_eq!((status.busy, status.stopped), (running, !running));
    }

    #[test]
    fn a_client_counts_before_it_opens_the_session() {
        let mut test = holder();
        let (_control, _frames) = test.connect();
        let attached = test
            .server
            .check_holder(false, false, Instant::now())
            .unwrap();
        test.session().detach(ConnectionId::TEST);
        let detached = test
            .server
            .check_holder(false, false, Instant::now())
            .unwrap();
        assert_eq!(detached.viewers, 0);
        assert_ne!(detached.connections, 0);
        assert_eq!(detached.connections, attached.connections);
    }

    #[test_case(true; "a goal came and went")]
    #[test_case(false; "remained idle")]
    fn unattended_expiry_starts_after_the_last_viewer(interrupted: bool) {
        let mut test = holder();
        test.session().owner.answers().withdraw_pending();
        let (_control, _frames) = test.connect();
        let now = Instant::now();
        let status = test.server.check_holder(true, true, now).unwrap();
        assert_eq!(status.viewers, 1);
        assert!(!status.stopped);
        test.session().detach(ConnectionId::TEST);
        let status = test.server.check_holder(true, true, now + EXPIRY).unwrap();
        assert_eq!(status.viewers, 0);
        assert_eq!(status.idle_for, Duration::ZERO);
        assert!(!status.stopped);
        if interrupted {
            let goal = &test.session().owner.handle().goal;
            goal.set(GOAL).unwrap();
            goal.clear();
        }
        let status = test
            .server
            .check_holder(true, true, now + EXPIRY + EXPIRY)
            .unwrap();
        assert_eq!(status.stopped, !interrupted);
    }
}
