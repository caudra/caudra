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

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use caudra_automation::event::{SessionView, StartedBy, TurnOutcome};
use caudra_automation::request::{AutomationError, OutboxClaim, SessionSignal};
use caudra_automation::snapshot::{AutomationEvent, SettleBlocker};
use caudra_providers::{AutomationEventOrigin, Message, PeerMessageOrigin};
use caudra_storage::id::{ControllerId, SessionId};
use caudra_storage::sessions::add_cost;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_workflow::{RunStatus, WorkflowError, WorkflowRequest, WorkflowResponse};
use event_listener::{Event, EventListener};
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlanEntry {
    /// Background tasks are suspended and stopped, and every live workflow run stops.
    #[default]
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

/// The client that shows a session and observes what its automations see itself: the session
/// leaves the observing to it, holds the automation events for it, and starts a `next` delivery's
/// turn only while it says the session may take one, and no other controller holds it.
#[derive(Default)]
pub struct ClientAutomations {
    ready: AtomicBool,
    held_by: StdMutex<HashSet<ControllerId>>,
    changed: Event,
}

impl ClientAutomations {
    /// Whether a delivery's turn may start, as the client and every other controller last said.
    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
            && self
                .held_by
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
    }

    /// Says for `controller`, other than the client, whether a delivery's turn may start.
    pub fn hold(&self, controller: ControllerId, ready: bool) {
        let mut held_by = self.held_by.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = if ready {
            held_by.remove(&controller)
        } else {
            held_by.insert(controller)
        };
        drop(held_by);
        if changed {
            self.changed.notify(usize::MAX);
        }
    }

    /// Says whether a delivery's turn may start: the session took its turn in as far as the
    /// client knows, and the client heard it settle.
    pub fn set_ready(&self, ready: bool) {
        if self.ready.swap(ready, Ordering::AcqRel) != ready {
            self.changed.notify(usize::MAX);
        }
    }

    pub fn listen(&self) -> EventListener {
        self.changed.listen()
    }
}

/// The session's workflow and automation runtimes, its background tasks' binding, and the
/// automation events task. Clones share them.
#[derive(Clone)]
pub struct SessionRuntimes(Arc<Inner>);

/// [`SessionRuntimes`] for a reader that must keep none of them running, nor what they hold.
#[derive(Clone)]
pub struct WeakRuntimes(Weak<Inner>);

impl WeakRuntimes {
    pub fn upgrade(&self) -> Option<SessionRuntimes> {
        self.0.upgrade().map(SessionRuntimes)
    }
}

struct Inner {
    session_id: SessionId,
    plan_entry: PlanEntry,
    save: SaveResponder,
    subscribers: Arc<Subscribers>,
    /// Woken each time the session starts an automation runtime.
    starts: Subscribers<()>,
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

/// A session's automation events from when they were subscribed, for the one client that takes
/// them.
#[derive(Clone, Default)]
pub struct HeldAutomationEvents(Arc<StdMutex<Option<Receiver<AutomationEvent>>>>);

impl HeldAutomationEvents {
    /// The events for the first caller, `None` for every later one.
    pub fn take(&self) -> Option<Receiver<AutomationEvent>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The in-process subscribers, each lossless.
struct Subscribers<T = AutomationEvent>(StdMutex<Vec<flume::Sender<T>>>);

impl<T> Default for Subscribers<T> {
    fn default() -> Self {
        Self(StdMutex::default())
    }
}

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
    pub fn new(session_id: SessionId, plan_entry: PlanEntry, save: SaveResponder) -> Self {
        Self(Arc::new(Inner {
            session_id,
            plan_entry,
            save,
            subscribers: Arc::default(),
            starts: Subscribers::default(),
            owned: StdMutex::default(),
        }))
    }

    pub fn session_id(&self) -> SessionId {
        self.0.session_id
    }

    pub fn downgrade(&self) -> WeakRuntimes {
        WeakRuntimes(Arc::downgrade(&self.0))
    }

    fn owned(&self) -> MutexGuard<'_, Owned> {
        self.0.owned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every automation event from now on, `SaveSession` only when the subscribers answer it.
    /// Subscribe before the runtime starts to see its first events.
    pub fn subscribe(&self) -> Receiver<AutomationEvent> {
        self.0.subscribers.subscribe()
    }

    /// A wake each time the session starts an automation runtime from now on, which announces
    /// no event of its own.
    pub fn watch_starts(&self) -> Receiver<()> {
        self.0.starts.subscribe()
    }

    /// [`Self::subscribe`] now, for a client that takes the events later.
    pub fn subscribe_held(&self) -> HeldAutomationEvents {
        HeldAutomationEvents(Arc::new(StdMutex::new(Some(self.subscribe()))))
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
        {
            let mut owned = self.owned();
            owned.automation = Some(runtime);
            owned.automations = Some(Arc::clone(&automations));
            owned.events = Some(EventsTask { stop, task });
        }
        self.0.starts.publish(());
        Some(automations)
    }

    pub fn workflow(&self) -> Option<WorkflowHandle> {
        self.owned().workflow.as_ref().map(WorkflowRuntime::handle)
    }

    pub fn automations(&self) -> Option<Arc<SessionAutomations>> {
        self.owned().automations.clone()
    }

    pub fn plan_entry(&self) -> PlanEntry {
        self.0.plan_entry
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

    /// Stops the workflow runtime, the automation runtime that reaches it
    /// first, so the next [`Self::start`] starts one where the session now is.
    pub async fn retire_workflow(&self) {
        let Some(runtime) = self.owned().workflow.take() else {
            return;
        };
        self.stop_automations().await;
        stop_workflow(runtime).await;
    }

    /// Drops the workflow runtime unclosed, as [`Self::retire_workflow`] abandons one whose
    /// shutdown outlives its timeout: its runs were never interrupted.
    #[cfg(debug_assertions)]
    pub fn abandon_workflow(&self) {
        drop(self.owned().workflow.take());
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
    /// took what was queued; then `interrupt`, the front end's own, once the background tasks
    /// know a shutdown cuts it off; the background tasks; and the workflow runtime. The
    /// automation handles keep the final mirror for the save that follows. The background tasks'
    /// failure to stop is the error.
    pub async fn shutdown(&self, interrupt: impl FnOnce()) -> Result<(), String> {
        self.stop_automations().await;
        let Owned {
            workflow,
            background,
            ..
        } = std::mem::take(&mut *self.owned());
        self.0.subscribers.close();
        self.0.starts.close();
        if let Some(background) = &background {
            background.begin_shutdown();
        }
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

impl<T: Clone> Subscribers<T> {
    fn lock(&self) -> MutexGuard<'_, Vec<flume::Sender<T>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn subscribe(&self) -> Receiver<T> {
        let (sender, receiver) = flume::unbounded();
        self.lock().push(sender);
        receiver
    }

    fn publish(&self, event: T) {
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

    #[cfg(debug_assertions)]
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
    let Some(workflow) = workflow else {
        return Ok(());
    };
    let Some(response) = ask(workflow, WorkflowRequest::Status { run_id: None }).await? else {
        return Ok(());
    };
    let WorkflowResponse::Runs(runs) = response else {
        return Err(WORKFLOW_STATUS_UNAVAILABLE.into());
    };
    for run in runs {
        if matches!(
            run.status,
            RunStatus::Active | RunStatus::Paused | RunStatus::BudgetLimited
        ) && ask(workflow, WorkflowRequest::Stop { run_id: run.run_id })
            .await?
            .is_none()
        {
            return Ok(());
        }
    }
    Ok(())
}

/// What the workflow runtime answers `request`, `None` once it closed: shutting down
/// interrupted every run it still had, so nothing is left to stop.
async fn ask(
    workflow: &WorkflowHandle,
    request: WorkflowRequest,
) -> Result<Option<WorkflowResponse>, String> {
    match workflow.request(request).await {
        Ok(response) => Ok(Some(response)),
        Err(WorkflowError::Unavailable) if workflow.closed() => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;

    use caudra_automation::request::AutomationRequest;
    use caudra_automation::snapshot::{ArmOrigin, FiringStatus, PauseSource};
    use caudra_config::FeatureFlags;
    use caudra_providers::{WorkflowEventOrigin, expand_message};
    use caudra_storage::sessions::SessionDatabase;
    use caudra_workflow::{LaunchRequest, RunSnapshot, WorkflowEvent};
    use serde_json::{Value, json};

    use super::*;
    use crate::agent::subagent::{CANCELLED, TaskIdentity};
    use crate::agent::task_runner::{TaskFuture, TaskOutcome, TaskRequest, TaskRunner};
    use crate::automation::frontend::saved_controls;
    use crate::automation::http::{
        HttpAnswer, HttpCall, HttpClient, HttpError, HttpErrorKind, HttpFuture,
    };
    use crate::automation::testing::AutomationFixture;
    use crate::cancel::{CancelMap, CancelToken};
    use crate::subagent_history::{SubagentHistoryLease, SubagentHistoryStore};
    use crate::{AgentMode, EventSender, StoredSession};

    const MODEL: &str = "test/model";
    const GREETER: &str = "greeter";
    const ARMED_FIELDS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const LOG_BODY: &str = r#"await log("seen");"#;
    const GATED: &str = "gated";
    const WORKFLOWS_DIR: &str = "workflows";
    const WORKFLOW_EXTENSION: &str = "ts";
    const WORKFLOW_SOURCE: &str = r#"export const meta = { name: "gated", description: "Waits on its gate" };
const first = await agent("one", { label: "gate" });
return first.output;
"#;
    const STARTER: &str = "starter";
    const STARTER_FIELDS: &str = r#"triggers: [{ kind: "armed" }], workflows: ["gated"]"#;
    const START_BODY: &str = r#"await start_workflow("gated", {});"#;
    const FETCHER: &str = "fetcher";
    const FETCHER_FIELDS: &str =
        r#"triggers: [{ kind: "armed" }], network: ["https://api.example.com"]"#;
    const FETCH_THEN_DELIVER: &str = r#"await http({ method: "GET", url: "https://api.example.com/v1/items" });
await notify("late");
await message("late");"#;
    const OK_STATUS: u16 = 200;
    const REPORT: &str = "the run finished";
    const UNANSWERED: &str = "the request was never answered";
    const NO_AUTOMATIONS: &str = "the session must start its automation runtime";
    const NO_WORKFLOWS: &str = "the session must start its workflow runtime";
    const EVENTS_CLOSED: &str = "the subscription must stay open while the runtime serves";
    const RUNNER_STOPPED: &str = "the gated runner must announce every agent it starts";
    const NOT_SENT: &str = "the firing must send its request";
    const STOPPED_FIRST: &str =
        "the automation runtime and its events must stop before the front end interrupts its work";
    const STOPPED_FOR_GOOD: &str = "a stopped runtime must take no request and fire nothing";
    const CONTROLS_KEPT: &str = "the final save must keep the stopped runtime's last controls";
    const SAME_RUNTIMES: &str =
        "a start for the session it serves must keep its running workflow and automation runtimes";
    const REBOUND: &str =
        "automations running when a workflow runtime starts must restart on that runtime";
    const DELIVERED_ONCE: &str =
        "a run that ended while no front end was attached must be delivered once, to the next one";
    const NOTHING_AFTER_DISARM: &str =
        "a disarm from one front end must end its firing for every front end, with nothing after";
    const SAME_FEED: &str = "every front end must see the same events, none dropped";
    const ONE_ARMING: &str =
        "two front ends arming one automation must make one arming, which both see";
    const NOTHING_AFTER_SHUTDOWN: &str =
        "a save that lands after the shutdown began must arm nothing and fire nothing";
    const INTERRUPTED_FIRST: &str = "a run the front end cancels at shutdown must already see the shutdown, or it ends cancelled";

    async fn completed(events: &Receiver<AutomationEvent>, name: &str) {
        until_event(events, |event| {
            matches!(event, AutomationEvent::Firing { firing, .. }
                if firing.automation == name && firing.status == FiringStatus::Completed)
        })
        .await;
    }

    /// Every event up to and including the first that matches `wanted`.
    async fn until_event(
        events: &Receiver<AutomationEvent>,
        wanted: impl Fn(&AutomationEvent) -> bool,
    ) -> Vec<AutomationEvent> {
        let mut seen = Vec::new();
        loop {
            let event = events.recv_async().await.expect(EVENTS_CLOSED);
            let found = wanted(&event);
            seen.push(event);
            if found {
                return seen;
            }
        }
    }

    fn firing_ids(events: &[AutomationEvent], name: &str) -> HashSet<String> {
        events
            .iter()
            .filter_map(|event| match event {
                AutomationEvent::Firing { firing, .. } if firing.automation == name => {
                    Some(firing.fire_id.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// Answers each agent once the test releases it, and announces each start, so a test can
    /// hold a run in flight without sleeping.
    struct GatedRunner {
        history: SubagentHistoryStore,
        entered: flume::Sender<()>,
        release: Receiver<()>,
    }

    impl TaskRunner for GatedRunner {
        fn reserve_task(
            &self,
            _task_id: Option<&str>,
            label: &str,
        ) -> Result<SubagentHistoryLease, String> {
            self.history.reserve_generated(label, |_| Ok(false))
        }

        fn run(&self, request: TaskRequest, cancel: CancelToken, _: EventSender) -> TaskFuture<'_> {
            Box::pin(async move {
                let task_id = request.task.requested().map(str::to_owned);
                let _ = self.entered.send(());
                let released = matches!(cancel.race(self.release.recv_async()).await, Ok(Ok(())));
                if let TaskIdentity::Reserved(lease) = request.task {
                    lease.complete(Vec::new());
                }
                TaskOutcome {
                    task_id,
                    mode: None,
                    model: None,
                    thinking: None,
                    success: released,
                    cancelled: !released,
                    output: Value::Null,
                    error: (!released).then(|| CANCELLED.to_owned()),
                    tokens_used: 0,
                    duration_ms: 0,
                    undelivered_guidance: Vec::new(),
                }
            })
        }
    }

    /// Holds every request until the test answers it through the sender it hands over.
    struct HeldHttp(flume::Sender<flume::Sender<Result<HttpAnswer, HttpError>>>);

    impl HttpClient for HeldHttp {
        fn send(&self, _: HttpCall) -> HttpFuture {
            let (reply, answered) = flume::bounded(1);
            let _ = self.0.send(reply);
            Box::pin(async move {
                answered
                    .recv_async()
                    .await
                    .unwrap_or_else(|_| Err(HttpError::new(HttpErrorKind::Transport, UNANSWERED)))
            })
        }
    }

    /// A saved session with [`GATED`] in its user workflows, whose one agent waits on the gate.
    struct Fixture {
        automations: AutomationFixture,
        runner: Arc<GatedRunner>,
        entered: Receiver<()>,
        release: flume::Sender<()>,
        events: Receiver<Envelope>,
        events_tx: flume::Sender<Envelope>,
    }

    impl Fixture {
        fn new() -> Self {
            let automations = AutomationFixture::default();
            let workflows = automations.config_dir().join(WORKFLOWS_DIR);
            fs::create_dir_all(&workflows).unwrap();
            fs::write(
                workflows.join(GATED).with_extension(WORKFLOW_EXTENSION),
                WORKFLOW_SOURCE,
            )
            .unwrap();
            let (entered_tx, entered) = flume::unbounded();
            let (release, released) = flume::unbounded();
            let (events_tx, events) = flume::unbounded();
            Self {
                automations,
                runner: Arc::new(GatedRunner {
                    history: SubagentHistoryStore::default(),
                    entered: entered_tx,
                    release: released,
                }),
                entered,
                release,
                events,
                events_tx,
            }
        }

        fn session_id(&self) -> SessionId {
            self.automations.session_id()
        }

        fn script(&self, name: &str, fields: &str, body: &str) {
            self.automations
                .script(&self.automations.user_scripts(), name, fields, body);
        }

        fn workflow(&self) -> WorkflowStart {
            WorkflowStart {
                deps: WorkflowDeps {
                    state_dir: self.automations.state_dir().clone(),
                    session_id: self.session_id(),
                    cwd: self.automations.project(),
                    user_config_dir: Some(self.automations.config_dir()),
                    remote_project_context: None,
                    runner: Arc::clone(&self.runner) as Arc<dyn TaskRunner>,
                    events: self.events_tx.clone().into(),
                    mode: Arc::new(|| AgentMode::Build),
                    subagent_cancels: Arc::new(CancelMap::new()),
                    features: FeatureFlags::all(),
                    keep_record: None,
                },
                decisions: None,
            }
        }

        fn start(&self, workflow: bool, launch: &[&str]) -> WorkStart {
            WorkStart {
                workflow: workflow.then(|| self.workflow()),
                background: None,
                automations: Some(self.automations.deps(self.session_id(), launch)),
            }
        }

        async fn entered(&self) {
            self.entered.recv_async().await.expect(RUNNER_STOPPED);
        }

        fn release(&self) {
            self.release.send(()).unwrap();
        }

        /// The next published snapshot of `run_id` in `status`.
        async fn settled(&self, run_id: &str, status: RunStatus) -> RunSnapshot {
            loop {
                let envelope = self.events.recv_async().await.expect(EVENTS_CLOSED);
                if let AgentEvent::Workflow(event) = &envelope.event
                    && let WorkflowEvent::Snapshot(snapshot) = event.as_ref()
                    && snapshot.run_id == run_id
                    && snapshot.status == status
                {
                    return *snapshot.clone();
                }
            }
        }

        /// Saves the run's report in the session's transcript, as a front end that delivered it
        /// does before acknowledging it.
        fn save_report(&self, origin: &WorkflowEventOrigin) {
            let mut database = SessionDatabase::open(self.automations.state_dir()).unwrap();
            let mut session: StoredSession = database.load(self.session_id()).unwrap();
            let message = Message::workflow_observation(REPORT.into(), origin.clone());
            for item in expand_message(&message, session.messages().last().map(|item| item.id)) {
                session.push_message(item);
            }
            database.save(&session, None).unwrap();
        }
    }

    async fn start_gated(workflow: &WorkflowHandle) -> RunSnapshot {
        match workflow
            .request(WorkflowRequest::Start(LaunchRequest {
                name: GATED.into(),
                args: json!({}),
                agent_budget: None,
            }))
            .await
        {
            Ok(WorkflowResponse::Started(run)) => *run,
            other => panic!("expected a started run, got {other:?}"),
        }
    }

    fn undelivered(workflow: &WorkflowHandle) -> Vec<WorkflowEventOrigin> {
        workflow
            .state()
            .runs
            .iter()
            .filter(|run| run.outbox_pending)
            .map(|run| WorkflowEventOrigin {
                run_id: run.run_id.clone(),
                revision: run.revision,
            })
            .collect()
    }

    fn unsaved(fixture: &AutomationFixture) -> StoredSession {
        StoredSession::new(MODEL, &fixture.project().to_string_lossy())
    }

    fn arm(name: &str) -> AutomationRequest {
        AutomationRequest::Arm {
            name: name.into(),
            args: None,
            origin: ArmOrigin::Manual,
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

    #[test]
    fn shutdown_marks_the_background_interrupted_before_the_front_end_cancels() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            let session_id = fixture.session_id();
            let background = BackgroundTasks::spawn(fixture.state_dir().clone(), session_id)
                .await
                .unwrap();
            let work =
                SessionRuntimes::new(session_id, PlanEntry::Keep, SaveResponder::Subscribers);
            work.start(WorkStart {
                workflow: None,
                background: Some(background.clone()),
                automations: None,
            })
            .await
            .unwrap();

            let mut interrupting = false;
            work.shutdown(|| interrupting = background.interrupting())
                .await
                .unwrap();

            assert!(interrupting, "{INTERRUPTED_FIRST}");
        });
    }

    /// A same-session respawn starts the session's work again: the run in flight finishes on
    /// the runtime it started on, which a second runtime would have marked interrupted.
    #[test]
    fn a_second_start_for_the_same_session_keeps_its_runs_and_automations() {
        smol::block_on(async {
            let fixture = Fixture::new();
            fixture.script(GREETER, ARMED_FIELDS, LOG_BODY);
            let work = SessionRuntimes::new(
                fixture.session_id(),
                PlanEntry::Keep,
                SaveResponder::Subscribers,
            );
            work.start(fixture.start(true, &[GREETER])).await.unwrap();
            let automations = work.automations().expect(NO_AUTOMATIONS);
            let run = start_gated(&work.workflow().expect(NO_WORKFLOWS)).await;
            fixture.entered().await;

            work.start(fixture.start(true, &[GREETER])).await.unwrap();
            fixture.release();
            fixture.settled(&run.run_id, RunStatus::Completed).await;

            let kept = work.automations().expect(NO_AUTOMATIONS);
            let statuses: Vec<_> = work
                .workflow()
                .expect(NO_WORKFLOWS)
                .state()
                .runs
                .iter()
                .map(|run| run.status)
                .collect();
            assert!(Arc::ptr_eq(&automations, &kept), "{SAME_RUNTIMES}");
            assert_eq!(statuses, [RunStatus::Completed], "{SAME_RUNTIMES}");
            work.shutdown(|| ()).await.unwrap();
        });
    }

    #[test]
    fn automations_running_when_the_workflow_runtime_starts_restart_on_it() {
        smol::block_on(async {
            let fixture = Fixture::new();
            fixture.script(STARTER, STARTER_FIELDS, START_BODY);
            let work = SessionRuntimes::new(
                fixture.session_id(),
                PlanEntry::Keep,
                SaveResponder::Subscribers,
            );
            let events = work.subscribe();
            work.start(fixture.start(false, &[])).await.unwrap();
            let unbound = work.automations().expect(NO_AUTOMATIONS);

            work.start(fixture.start(true, &[STARTER])).await.unwrap();
            completed(&events, STARTER).await;
            fixture.entered().await;

            let rebound = work.automations().expect(NO_AUTOMATIONS);
            let runs = work.workflow().expect(NO_WORKFLOWS).state().runs.len();
            assert!(!Arc::ptr_eq(&unbound, &rebound), "{REBOUND}");
            assert!(
                matches!(
                    unbound.handle().request(AutomationRequest::List).await,
                    Err(AutomationError::Unavailable)
                ),
                "{REBOUND}"
            );
            assert_eq!(runs, 1, "{REBOUND}");
            fixture.release();
            work.shutdown(|| ()).await.unwrap();
        });
    }

    /// The tab's handles go with it; the session's work does not. A respawn reattaches.
    #[test]
    fn a_run_that_ends_while_its_tab_is_retired_is_delivered_once_on_reopen() {
        smol::block_on(async {
            let fixture = Fixture::new();
            let work = SessionRuntimes::new(
                fixture.session_id(),
                PlanEntry::Keep,
                SaveResponder::Subscribers,
            );
            work.start(fixture.start(true, &[])).await.unwrap();
            let tab = (work.workflow().expect(NO_WORKFLOWS), work.subscribe());
            let run = start_gated(&tab.0).await;
            fixture.entered().await;

            drop(tab);
            fixture.release();
            let done = fixture.settled(&run.run_id, RunStatus::Completed).await;
            work.start(fixture.start(true, &[])).await.unwrap();
            let reopened = work.workflow().expect(NO_WORKFLOWS);
            let delivered = undelivered(&reopened);
            for origin in &delivered {
                fixture.save_report(origin);
                reopened
                    .request(WorkflowRequest::AckCompletion {
                        run_id: origin.run_id.clone(),
                        revision: origin.revision,
                    })
                    .await
                    .unwrap();
            }
            let again = undelivered(&work.workflow().expect(NO_WORKFLOWS));

            assert_eq!(
                delivered,
                [WorkflowEventOrigin {
                    run_id: done.run_id,
                    revision: done.revision,
                }],
                "{DELIVERED_ONCE}"
            );
            assert_eq!(again, [], "{DELIVERED_ONCE}");
            work.shutdown(|| ()).await.unwrap();
        });
    }

    /// The answer the firing waited on arrives right after the disarm's ack.
    #[test]
    fn a_disarm_from_one_front_end_during_a_firing_leaves_nothing_of_it_for_either() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            fixture.script(
                &fixture.user_scripts(),
                FETCHER,
                FETCHER_FIELDS,
                FETCH_THEN_DELIVER,
            );
            let session_id = fixture.session_id();
            let work =
                SessionRuntimes::new(session_id, PlanEntry::Keep, SaveResponder::Subscribers);
            let (tui, ade) = (work.subscribe(), work.subscribe());
            let (sent, requests) = flume::unbounded();
            work.start(WorkStart {
                workflow: None,
                background: None,
                automations: Some(AutomationDeps {
                    http: Some(Arc::new(HeldHttp(sent))),
                    ..fixture.deps(session_id, &[FETCHER])
                }),
            })
            .await
            .unwrap();
            let automations = work.automations().expect(NO_AUTOMATIONS);
            let reply = requests.recv_async().await.expect(NOT_SENT);

            automations
                .handle()
                .request(AutomationRequest::Disarm {
                    name: FETCHER.into(),
                })
                .await
                .unwrap();
            let _ = reply.send(Ok(HttpAnswer {
                status: OK_STATUS,
                body: Vec::new(),
                truncated: false,
            }));
            automations
                .handle()
                .request(AutomationRequest::List)
                .await
                .unwrap();
            work.shutdown(|| ()).await.unwrap();
            let (seen_by_tui, seen_by_ade): (Vec<_>, Vec<_>) =
                (tui.drain().collect(), ade.drain().collect());

            let after_disarm = seen_by_tui.iter().any(|event| match event {
                AutomationEvent::Notice { .. } => true,
                AutomationEvent::Outbox(items) => !items.is_empty(),
                AutomationEvent::Firing { firing, .. } => firing.status == FiringStatus::Completed,
                _ => false,
            });
            let ended: Vec<_> = seen_by_tui
                .iter()
                .filter_map(|event| match event {
                    AutomationEvent::Firing { firing, .. } if !firing.status.is_pending() => {
                        Some(firing.status)
                    }
                    _ => None,
                })
                .collect();
            assert!(!after_disarm, "{NOTHING_AFTER_DISARM}");
            assert_eq!(ended, [FiringStatus::Cancelled], "{NOTHING_AFTER_DISARM}");
            assert!(
                automations.handle().state().outbox.is_empty(),
                "{NOTHING_AFTER_DISARM}"
            );
            assert_eq!(seen_by_tui, seen_by_ade, "{SAME_FEED}");
        });
    }

    /// Both armings wait on the session's record, so the race lands on one save and one arming.
    #[test]
    fn two_front_ends_arming_one_automation_make_one_arming_both_see() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            fixture.script(&fixture.user_scripts(), GREETER, ARMED_FIELDS, LOG_BODY);
            let mut session = unsaved(&fixture);
            let work =
                SessionRuntimes::new(session.id, PlanEntry::Keep, SaveResponder::Subscribers);
            let (tui, ade) = (work.subscribe(), work.subscribe());
            work.start(WorkStart {
                workflow: None,
                background: None,
                automations: Some(fixture.deps(session.id, &[])),
            })
            .await
            .unwrap();
            let handle = work.automations().expect(NO_AUTOMATIONS).handle().clone();

            let (from_tui, from_ade) =
                future::zip(handle.request(arm(GREETER)), handle.request(arm(GREETER))).await;
            let mut seen_by_tui =
                until_event(&tui, |event| matches!(event, AutomationEvent::SaveSession)).await;
            session.save(fixture.state_dir()).unwrap();
            handle.signal(SessionSignal::Saved);
            seen_by_tui.extend(
                until_event(&tui, |event| {
                    matches!(event, AutomationEvent::Firing { firing, .. }
                        if firing.automation == GREETER && !firing.status.is_pending())
                })
                .await,
            );
            work.shutdown(|| ()).await.unwrap();
            seen_by_tui.extend(tui.drain());
            let seen_by_ade: Vec<_> = ade.drain().collect();

            let saves = seen_by_tui
                .iter()
                .filter(|event| matches!(event, AutomationEvent::SaveSession))
                .count();
            assert!(from_tui.is_ok() && from_ade.is_ok(), "{ONE_ARMING}");
            assert_eq!(saves, 1, "{ONE_ARMING}");
            assert_eq!(firing_ids(&seen_by_tui, GREETER).len(), 1, "{ONE_ARMING}");
            assert_eq!(saved_controls(&handle).armed, [GREETER], "{ONE_ARMING}");
            assert_eq!(seen_by_tui, seen_by_ade, "{SAME_FEED}");
        });
    }

    /// The exit begins while the events task waits on the save: the runtime hears the stop
    /// before the `Saved` that save leads to.
    #[test]
    fn an_exit_while_an_arming_waits_on_its_save_writes_nothing_after_shutdown() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            fixture.script(&fixture.user_scripts(), GREETER, ARMED_FIELDS, LOG_BODY);
            let session = unsaved(&fixture);
            let session_id = session.id;
            let (entered_tx, entered) = flume::bounded(1);
            let (release, released) = flume::bounded::<()>(1);
            let (wrote, writes) = flume::unbounded();
            let state_dir = fixture.state_dir().clone();
            let save: SessionSave = Arc::new(move |_| {
                let (mut session, state_dir) = (session.clone(), state_dir.clone());
                let (entered, released, wrote) =
                    (entered_tx.clone(), released.clone(), wrote.clone());
                Box::pin(async move {
                    let _ = entered.send(());
                    let _ = released.recv_async().await;
                    session.save(&state_dir).unwrap();
                    let _ = wrote.send(());
                    true
                })
            });
            let work =
                SessionRuntimes::new(session_id, PlanEntry::Drain, SaveResponder::Await(save));
            work.start(WorkStart {
                workflow: None,
                background: None,
                automations: Some(fixture.deps(session_id, &[])),
            })
            .await
            .unwrap();
            let automations = work.automations().expect(NO_AUTOMATIONS);
            automations.handle().request(arm(GREETER)).await.unwrap();
            entered.recv_async().await.unwrap();

            let (stopped, ()) = future::zip(work.shutdown(|| ()), async {
                release.send(()).unwrap();
            })
            .await;
            stopped.unwrap();
            let writes_by_shutdown = writes.drain().count();
            let reopened = fixture.spawn_session(session_id, &[]).await;
            let state = reopened.handle().state();
            reopened.shutdown().await;

            assert_eq!(writes_by_shutdown, 1, "{NOTHING_AFTER_SHUTDOWN}");
            assert!(
                state
                    .find(GREETER)
                    .is_some_and(|greeter| greeter.armed.is_none())
                    && state.recent.is_empty(),
                "{NOTHING_AFTER_SHUTDOWN}"
            );
        });
    }
}
