//! A session's workflow and automation runtimes for the session's whole life, whichever front end
//! drives it. [`SessionRuntimes`] starts them, binds the session's background tasks to the
//! workflow runtime, serves the automation runtime's events, and stops everything in one order.
//! [`SessionAutomations`] is the running automation runtime as the front end reports to it: the
//! one signal tally of the session, and the events each subscriber takes.
//!
//! What still differs between front ends is a parameter: the automation catalog's
//! [`Frontend`](crate::automation::catalog::Frontend) and the working directory travel in the
//! runtime deps, [`SaveResponder`] answers a `SaveSession`, and [`PlanEntry`] says whether a
//! move into plan mode stops the session's work.

use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_automation::event::{SessionView, StartedBy, TurnOutcome};
use caudra_automation::request::{AutomationError, OutboxClaim, SessionSignal};
use caudra_automation::snapshot::{AutomationEvent, SettleBlocker};
use caudra_providers::{AutomationEventOrigin, Message, PeerMessageOrigin};
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::add_cost;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_workflow::{RunStatus, WorkflowError, WorkflowRequest, WorkflowResponse};
use flume::Receiver;
use futures_lite::future::{self, Boxed};
use smol::{Task, Timer};
use tracing::{debug, info, warn};

use crate::automation::frontend::{
    InputWait, SessionSignals, claim_next, delivery_due, goal_finished, goal_stalled, run_end,
    stop_runtime,
};
use crate::automation::handle::AutomationHandle;
use crate::automation::manager::{AutomationRuntime, RuntimeDeps as AutomationDeps};
use crate::automation::workflows::Workflows;
use crate::background::BackgroundTasks;
use crate::decisions::Decisions;
use crate::headless::billed_cost;
use crate::peers::WorkReported;
use crate::workflow::{RuntimeDeps as WorkflowDeps, WorkflowHandle, WorkflowRuntime};
use crate::{AgentEvent, Envelope, GoalHandle, GoalSnapshot};

/// How long a session waits for its workflow runs to interrupt and journal before letting the
/// runtime go. Past this the store may miss the final row, which the next open repairs by
/// marking the run interrupted.
const WORKFLOW_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const WORKFLOW_STATUS_UNAVAILABLE: &str = "Workflow status unavailable while stopping session";

/// Whether a move into plan mode stops the work build mode admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanEntry {
    /// Background tasks are suspended and stopped, and every live workflow run stops.
    Drain,
    /// The work keeps going.
    Keep,
}

/// Saves the session for its automation runtime, and says whether the save went through. It is
/// told the run a failure reports under.
pub type SessionSave = Arc<dyn Fn(u64) -> Boxed<bool> + Send + Sync>;

/// Who answers the runtime's `SaveSession`.
#[derive(Clone)]
pub enum SaveResponder {
    /// The subscribers take it like any other event, and answer it on their own thread with
    /// `SessionSignal::Saved` once the session is saved.
    Subscribers,
    /// The events task awaits the save, then signals `Saved` once it went through.
    Await(SessionSave),
}

/// The workflow runtime a session starts with, and the decisions its agents may ask.
pub struct WorkflowStart {
    pub deps: WorkflowDeps,
    pub decisions: Option<Decisions>,
}

/// What a session starts with. The background tasks bind to the workflow runtime and stop in
/// their place in the shutdown order.
pub struct WorkStart {
    pub workflow: Option<WorkflowStart>,
    pub background: Option<BackgroundTasks>,
    /// Its `workflows` are the workflow runtime's, whatever the caller left there.
    pub automations: Option<AutomationDeps>,
}

/// The session as its front end sees it now.
pub struct ObservedSession {
    /// When the status began is the tally's to say, so `status_since` is ignored.
    pub facts: SessionView,
    pub goal: Option<GoalSnapshot>,
    /// What the session waits on a person for.
    pub wait: Option<InputWait>,
    /// What keeps the session from settling; empty once it has.
    pub blockers: Vec<SettleBlocker>,
}

/// The session's workflow and automation runtimes, its background tasks' binding, and the
/// automation events task. Clones share them.
#[derive(Clone)]
pub struct SessionRuntimes(Arc<Inner>);

struct Inner {
    session_id: CaudraId,
    plan_entry: PlanEntry,
    save: SaveResponder,
    subscribers: Arc<Subscribers>,
    owned: StdMutex<Owned>,
}

#[derive(Default)]
struct Owned {
    workflow: Option<WorkflowRuntime>,
    automation: Option<AutomationRuntime>,
    automations: Option<Arc<SessionAutomations>>,
    events: Option<EventsTask>,
    background: Option<BackgroundTasks>,
}

/// Serves the automation runtime's events until `stop` closes.
struct EventsTask {
    stop: flume::Sender<()>,
    task: Task<()>,
}

/// The in-process subscribers, each lossless.
#[derive(Default)]
struct Subscribers(StdMutex<Vec<flume::Sender<AutomationEvent>>>);

/// A session's running automation runtime, as its front end reports to it: what the runtime
/// last heard, so each signal goes out on a change only, and what it announces.
pub struct SessionAutomations {
    handle: AutomationHandle,
    tally: StdMutex<Tally>,
    subscribers: Arc<Subscribers>,
}

struct Tally {
    signals: SessionSignals,
    /// The main run the runtime last heard start; it is in flight until its end is forwarded.
    run: Option<u64>,
    /// The session's running API spend in USD, the bill it resumed with included.
    cost: Option<f64>,
}

impl SessionRuntimes {
    pub fn new(session_id: CaudraId, plan_entry: PlanEntry, save: SaveResponder) -> Self {
        Self(Arc::new(Inner {
            session_id,
            plan_entry,
            save,
            subscribers: Arc::default(),
            owned: StdMutex::default(),
        }))
    }

    pub fn session_id(&self) -> CaudraId {
        self.0.session_id
    }

    fn owned(&self) -> MutexGuard<'_, Owned> {
        self.0.owned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every automation event from now on, `SaveSession` only when the subscribers answer it.
    /// Subscribe before the runtime starts to see its first events.
    pub fn subscribe(&self) -> Receiver<AutomationEvent> {
        self.0.subscribers.subscribe()
    }

    /// Takes the background tasks, starts the workflow runtime unless one runs, binds the
    /// background tasks to a runtime it starts, then starts the automation runtime on it. A
    /// runtime that cannot start leaves the session without it. A binding that fails stops the
    /// workflow runtime and fails the start, with nothing else started. Automations that run
    /// when a workflow runtime starts reach none, so they stop until started again on it.
    pub async fn start(&self, start: WorkStart) -> Result<(), WorkflowError> {
        let WorkStart {
            workflow,
            background,
            automations,
        } = start;
        self.owned().background.clone_from(&background);
        if let Some(WorkflowStart { deps, decisions }) = workflow
            && self.workflow().is_none()
        {
            let session_id = deps.session_id;
            let spawned = WorkflowRuntime::spawn(deps, decisions)
                .await
                .map_err(
                    |error| warn!(%error, %session_id, "workflow runtime unavailable for this session"),
                )
                .ok();
            if let (Some(runtime), Some(background)) = (&spawned, &background)
                && let Err(error) = runtime.handle().bind_background(background.clone()).await
            {
                warn!(%error, %session_id, "workflow background admission binding failed");
                if let Some(runtime) = spawned {
                    stop_workflow(runtime).await;
                }
                return Err(error);
            }
            if spawned.is_some() && self.automations().is_some() {
                self.stop_automations().await;
            }
            self.owned().workflow = spawned;
        }
        if let Some(deps) = automations {
            self.start_automations(deps).await;
        }
        Ok(())
    }

    /// Starts the automation runtime on the session's workflow runtime, unless one serves the
    /// session already, and serves its events. `None` when it cannot start.
    pub async fn start_automations(
        &self,
        mut deps: AutomationDeps,
    ) -> Option<Arc<SessionAutomations>> {
        if let Some(running) = self.automations() {
            return Some(running);
        }
        deps.workflows = self
            .workflow()
            .map(|workflow| Arc::new(workflow) as Arc<dyn Workflows>);
        let session_id = deps.session_id;
        let facts = deps.facts.clone();
        let runtime = AutomationRuntime::spawn(deps)
            .await
            .map_err(
                |error| warn!(%error, %session_id, "automation runtime unavailable for this session"),
            )
            .ok()?;
        info!(%session_id, "automation runtime started");
        let automations = Arc::new(SessionAutomations::new(
            runtime.handle(),
            facts,
            Arc::clone(&self.0.subscribers),
        ));
        let (stop, stopped) = flume::bounded(1);
        let task = smol::spawn(serve_events(
            Arc::clone(&automations),
            stopped,
            self.0.save.clone(),
        ));
        let mut owned = self.owned();
        owned.automation = Some(runtime);
        owned.automations = Some(Arc::clone(&automations));
        owned.events = Some(EventsTask { stop, task });
        Some(automations)
    }

    pub fn workflow(&self) -> Option<WorkflowHandle> {
        self.owned().workflow.as_ref().map(WorkflowRuntime::handle)
    }

    pub fn automations(&self) -> Option<Arc<SessionAutomations>> {
        self.owned().automations.clone()
    }

    /// A move into plan mode: as [`PlanEntry`] says, it suspends and stops the background
    /// tasks, and stops every live workflow run.
    pub async fn enter_plan(&self) -> Result<(), String> {
        if self.0.plan_entry == PlanEntry::Keep {
            return Ok(());
        }
        let (background, workflow) = {
            let owned = self.owned();
            (
                owned.background.clone(),
                owned.workflow.as_ref().map(WorkflowRuntime::handle),
            )
        };
        let _transition = background
            .as_ref()
            .map(BackgroundTasks::suspend)
            .transpose()?;
        drain_work(background.as_ref(), workflow.as_ref()).await
    }

    /// Stops the automation runtime, then its events task once it took what was queued. The
    /// subscribers stay for the runtime that starts next; the handles keep the final mirror.
    pub async fn stop_automations(&self) {
        let (automation, events) = {
            let mut owned = self.owned();
            owned.automations = None;
            (owned.automation.take(), owned.events.take())
        };
        if let Some(runtime) = automation {
            stop_runtime(runtime).await;
        }
        if let Some(EventsTask { stop, task }) = events {
            drop(stop);
            task.await;
        }
    }

    /// Stops everything the session runs, in one order: the automation runtime, so no firing
    /// starts during the teardown and no run it interrupts reaches it; its events task, after it
    /// took what was queued; then `interrupt`, the front end's own; the background tasks; and
    /// the workflow runtime. The automation handles keep the final mirror for the save that
    /// follows. The background tasks' failure to stop is the error.
    pub async fn shutdown(&self, interrupt: impl FnOnce()) -> Result<(), String> {
        self.stop_automations().await;
        let Owned {
            workflow,
            background,
            ..
        } = std::mem::take(&mut *self.owned());
        self.0.subscribers.close();
        interrupt();
        let stopped = match &background {
            Some(background) => background.shutdown().await,
            None => Ok(()),
        };
        if let Some(runtime) = workflow {
            stop_workflow(runtime).await;
        }
        stopped
    }
}

impl Subscribers {
    fn lock(&self) -> MutexGuard<'_, Vec<flume::Sender<AutomationEvent>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn subscribe(&self) -> Receiver<AutomationEvent> {
        let (sender, receiver) = flume::unbounded();
        self.lock().push(sender);
        receiver
    }

    fn publish(&self, event: AutomationEvent) {
        self.lock()
            .retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }

    fn close(&self) {
        self.lock().clear();
    }
}

impl SessionAutomations {
    fn new(handle: AutomationHandle, facts: SessionView, subscribers: Arc<Subscribers>) -> Self {
        Self {
            handle,
            tally: StdMutex::new(Tally {
                cost: facts.cost,
                signals: SessionSignals::new(facts),
                run: None,
            }),
            subscribers,
        }
    }

    pub fn handle(&self) -> &AutomationHandle {
        &self.handle
    }

    fn tally(&self) -> MutexGuard<'_, Tally> {
        self.tally.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells the runtime what the session looks like now: its facts, what it waits on a person
    /// for, then what keeps it from settling.
    pub fn observe(&self, observed: ObservedSession) {
        let now = self.handle.now_ms();
        let ObservedSession {
            mut facts,
            goal,
            wait,
            blockers,
        } = observed;
        let signals = {
            let mut tally = self.tally();
            tally.signals.observe_goal(goal);
            facts.status_since = tally.signals.status_since(facts.status, now);
            [
                tally.signals.facts(facts),
                tally.signals.wait(wait),
                tally.signals.settle(blockers, now),
            ]
        };
        for signal in signals.into_iter().flatten() {
            self.handle.signal(signal);
        }
    }

    /// Main run `run_id` started with the session's spend at `cost`, so the session is busy
    /// until its end.
    pub fn run_started(&self, run_id: u64, started_by: StartedBy, cost: Option<f64>) {
        let mut tally = self.tally();
        tally.run = Some(run_id);
        tally
            .signals
            .run_started(started_by, self.handle.now_ms(), cost);
    }

    /// The main run in flight ended with the session's spend at `cost`.
    pub fn run_ended(&self, outcome: TurnOutcome, error: Option<String>, cost: Option<f64>) {
        let signal = self.tally().signals.run_ended(outcome, error, cost);
        self.handle.signal(signal);
    }

    /// The main run in flight took in an automation message.
    pub fn injected(&self, origin: &AutomationEventOrigin) {
        self.tally().signals.injected(origin);
    }

    /// The main run in flight took in a peer message, which may name who started the busy
    /// period.
    pub fn peer_injected(&self, origin: &PeerMessageOrigin) {
        self.tally().signals.busy.peer_injected(origin);
    }

    /// What became of the session's group work, for the busy period.
    pub fn work_reported(&self, report: WorkReported) {
        self.tally().signals.busy.work_reported(report);
    }

    /// The main run in flight completed a turn with `message`.
    pub fn turn_complete(&self, message: &Message) {
        self.tally().signals.turn_complete(message);
    }

    /// The goal was cleared after an error.
    pub fn goal_cleared(&self, condition: &str, message: &str, autopilot_owned: bool) {
        let signal = self
            .tally()
            .signals
            .goal_cleared(condition, message, autopilot_owned);
        self.handle.signal(signal);
    }

    /// What the runtime last heard the session waits on a person for.
    pub fn input(&self) -> Option<InputWait> {
        self.tally().signals.input().cloned()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn signals<R>(&self, read: impl FnOnce(&mut SessionSignals) -> R) -> R {
        read(&mut self.tally().signals)
    }

    /// Follows a forwarded event: the session's spend, the goal's end, and for the main run in
    /// flight the automation messages it took, its response so far and its end.
    pub fn forwarded(&self, envelope: &Envelope, goal: &GoalHandle) {
        let signal = {
            let mut tally = self.tally();
            add_cost(&mut tally.cost, billed_cost(&envelope.event));
            let main_run = envelope.subagent.is_none()
                && envelope.task.is_none()
                && tally.signals.running()
                && tally.run == Some(envelope.run_id);
            match &envelope.event {
                AgentEvent::GoalFinished {
                    result,
                    autopilot_owned,
                } => Some(goal_finished(result, *autopilot_owned)),
                AgentEvent::GoalClearedAfterError {
                    condition,
                    message,
                    autopilot_owned,
                } => Some(
                    tally
                        .signals
                        .goal_cleared(condition, message, *autopilot_owned),
                ),
                AgentEvent::GoalEvaluation { .. } | AgentEvent::GoalEvaluationFailed { .. } => {
                    tally.signals.observe_goal(goal.snapshot());
                    None
                }
                AgentEvent::GoalStalled {
                    autopilot_owned, ..
                }
                | AgentEvent::GoalLoopCap {
                    autopilot_owned, ..
                } => goal
                    .snapshot()
                    .map(|goal| goal_stalled(&goal, *autopilot_owned)),
                AgentEvent::Injected {
                    automation_event: Some(origin),
                    ..
                } if main_run => {
                    tally.signals.injected(origin);
                    None
                }
                AgentEvent::TurnComplete(turn)
                    if main_run && matches!(turn.purpose, LedgerPurpose::Chat) =>
                {
                    tally.signals.turn_complete(&turn.message);
                    None
                }
                event if main_run => run_end(event).map(|(outcome, error)| {
                    let cost = tally.cost;
                    tally.signals.run_ended(outcome, error, cost)
                }),
                _ => None,
            }
        };
        if let Some(signal) = signal {
            self.handle.signal(signal);
        }
    }

    /// Whether the blockers would tell the runtime anything new.
    pub fn changes(&self, blockers: &[SettleBlocker]) -> bool {
        self.tally().signals.changes(blockers)
    }

    /// What keeps the session from settling: `Busy` while session work is pending or a run is,
    /// then `others`.
    pub fn blockers(
        &self,
        work_pending: bool,
        mut others: Vec<SettleBlocker>,
    ) -> Vec<SettleBlocker> {
        if work_pending || self.running() {
            others.insert(0, SettleBlocker::Busy);
        }
        others
    }

    /// Whether a main run started whose end was not forwarded yet. Its last response and cost
    /// come with that end, so the session stays busy until then.
    pub fn running(&self) -> bool {
        self.tally().signals.running()
    }

    /// The run a failure outside the session's own runs reports under: the one in flight, or
    /// the last to end.
    pub fn last_run(&self) -> u64 {
        self.tally().run.unwrap_or_default()
    }

    /// The session's running API spend in USD.
    pub fn cost(&self) -> Option<f64> {
        self.tally().cost
    }

    /// Whether a `next` item could start a turn now: the runtime heard the session settle, and
    /// an item waits on nothing that still holds.
    pub fn due(&self) -> bool {
        self.tally().signals.settled() && delivery_due(&self.handle)
    }

    /// Claims the next item for the turn about to start. A stopping runtime keeps its items.
    pub async fn claim(&self) -> Option<OutboxClaim> {
        let session_id = self.handle.session_id();
        match claim_next(&self.handle).await {
            Ok(claim) => claim,
            Err(AutomationError::Unavailable) => {
                debug!(%session_id, "automation runtime stopped before its delivery claim");
                None
            }
            Err(error) => {
                warn!(%error, %session_id, "automation delivery claim failed");
                None
            }
        }
    }

    /// Announces `event` to every subscriber, as the runtime's own events are.
    pub fn announce(&self, event: AutomationEvent) {
        self.subscribers.publish(event);
    }
}

/// Serves the runtime's events, taking what is queued before `stop` closes: `SaveSession` goes
/// to the save responder, and everything else to the subscribers.
async fn serve_events(
    automations: Arc<SessionAutomations>,
    stop: Receiver<()>,
    save: SaveResponder,
) {
    let events = automations.handle.events();
    loop {
        let event = future::or(async { events.recv_async().await.ok() }, async {
            let _ = stop.recv_async().await;
            None
        })
        .await;
        match (event, &save) {
            (None, _) => break,
            (Some(AutomationEvent::SaveSession), SaveResponder::Await(save)) => {
                if save(automations.last_run()).await {
                    automations.handle.signal(SessionSignal::Saved);
                }
            }
            (Some(event), _) => automations.announce(event),
        }
    }
}

/// Interrupts every run and waits, for a bounded time, for its agents and store to close, so
/// nothing of the session's runtime survives into the next one.
async fn stop_workflow(runtime: WorkflowRuntime) {
    info!("workflow runtime shutting down");
    let closed = future::or(
        async {
            runtime.shutdown().await;
            true
        },
        async {
            Timer::after(WORKFLOW_SHUTDOWN_TIMEOUT).await;
            false
        },
    )
    .await;
    if !closed {
        warn!(
            timeout = ?WORKFLOW_SHUTDOWN_TIMEOUT,
            "workflow runtime did not close in time, abandoning it"
        );
    }
}

/// Stops the background tasks and every live workflow run.
pub(crate) async fn drain_work(
    background: Option<&BackgroundTasks>,
    workflow: Option<&WorkflowHandle>,
) -> Result<(), String> {
    if let Some(background) = background {
        background.stop().await?;
    }
    if let Some(workflow) = workflow {
        let response = workflow
            .request(WorkflowRequest::Status { run_id: None })
            .await
            .map_err(|error| error.to_string())?;
        let WorkflowResponse::Runs(runs) = response else {
            return Err(WORKFLOW_STATUS_UNAVAILABLE.into());
        };
        for run in runs {
            if matches!(
                run.status,
                RunStatus::Active | RunStatus::Paused | RunStatus::BudgetLimited
            ) {
                workflow
                    .request(WorkflowRequest::Stop { run_id: run.run_id })
                    .await
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use caudra_automation::request::AutomationRequest;
    use caudra_automation::snapshot::{FiringStatus, PauseSource};

    use super::*;
    use crate::automation::frontend::saved_controls;
    use crate::automation::testing::AutomationFixture;

    const GREETER: &str = "greeter";
    const ARMED_FIELDS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const LOG_BODY: &str = r#"await log("seen");"#;
    const NO_AUTOMATIONS: &str = "the session must start its automation runtime";
    const EVENTS_CLOSED: &str = "the subscription must stay open while the runtime serves";
    const STOPPED_FIRST: &str =
        "the automation runtime and its events must stop before the front end interrupts its work";
    const STOPPED_FOR_GOOD: &str = "a stopped runtime must take no request and fire nothing";
    const CONTROLS_KEPT: &str = "the final save must keep the stopped runtime's last controls";

    async fn completed(events: &Receiver<AutomationEvent>, name: &str) {
        loop {
            if let AutomationEvent::Firing { firing, .. } =
                events.recv_async().await.expect(EVENTS_CLOSED)
                && firing.automation == name
                && firing.status == FiringStatus::Completed
            {
                return;
            }
        }
    }

    #[test]
    fn shutdown_stops_automations_first_and_keeps_their_final_controls() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            fixture.script(&fixture.user_scripts(), GREETER, ARMED_FIELDS, LOG_BODY);
            let session_id = fixture.session_id();
            let work =
                SessionRuntimes::new(session_id, PlanEntry::Keep, SaveResponder::Subscribers);
            let events = work.subscribe();
            work.start(WorkStart {
                workflow: None,
                background: None,
                automations: Some(fixture.deps(session_id, &[GREETER])),
            })
            .await
            .unwrap();
            let automations = work.automations().expect(NO_AUTOMATIONS);
            completed(&events, GREETER).await;
            automations.handle().signal(SessionSignal::Pause {
                by: PauseSource::User,
            });
            automations
                .handle()
                .request(AutomationRequest::List)
                .await
                .unwrap();

            let mut stopped_first = false;
            work.shutdown(|| {
                stopped_first =
                    AutomationHandle::lookup(session_id).is_none() && events.is_disconnected();
            })
            .await
            .unwrap();
            let after_stop = automations.handle().request(AutomationRequest::List).await;
            let firings_after_stop = events
                .drain()
                .filter(|event| matches!(event, AutomationEvent::Firing { firing, .. } if firing.status.is_pending()))
                .count();
            let controls = saved_controls(automations.handle());

            assert!(stopped_first, "{STOPPED_FIRST}");
            assert!(
                matches!(after_stop, Err(AutomationError::Unavailable)) && firings_after_stop == 0,
                "{STOPPED_FOR_GOOD}"
            );
            assert!(work.automations().is_none(), "{STOPPED_FOR_GOOD}");
            assert_eq!(
                (controls.armed, controls.pause.is_some()),
                (vec![GREETER.to_owned()], true),
                "{CONTROLS_KEPT}"
            );
        });
    }
}
