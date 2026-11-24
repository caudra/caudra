//! A session's automation runtime for the session's whole life, whichever front end drives it.
//! [`SessionRuntimes`] starts it, keeps the session's background tasks, serves the automation
//! runtime's events, and stops everything in one order.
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

use caudra_automation::event::{SessionView, StartedBy, TurnOutcome};
use caudra_automation::request::{AutomationError, OutboxClaim, SessionSignal};
use caudra_automation::snapshot::{AutomationEvent, SettleBlocker};
use caudra_providers::{AutomationEventOrigin, Message, PeerMessageOrigin};
use caudra_storage::id::{ControllerId, SessionId};
use caudra_storage::sessions::add_cost;
use caudra_storage::usage_ledger::LedgerPurpose;
use event_listener::{Event, EventListener};
use flume::Receiver;
use futures_lite::future::{self, Boxed};
use smol::Task;
use tracing::{debug, info, warn};

use crate::automation::frontend::{
    InputWait, SessionSignals, claim_next, delivery_due, goal_finished, goal_stalled, run_end,
    stop_runtime,
};
use crate::automation::handle::AutomationHandle;
use crate::automation::manager::{AutomationRuntime, RuntimeDeps as AutomationDeps};
use crate::background::BackgroundTasks;
use crate::headless::billed_cost;
use crate::peers::WorkReported;
use crate::{AgentEvent, Envelope, GoalHandle, GoalSnapshot};

/// Whether a move into plan mode stops the work build mode admitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlanEntry {
    /// Background tasks are suspended and stopped.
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

/// What a session starts with. The background tasks stop in their place in the shutdown order.
pub struct WorkStart {
    pub background: Option<BackgroundTasks>,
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

/// The session's automation runtime, its background tasks, and the automation events task.
/// Clones share them.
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

    /// Takes the background tasks, then starts the automation runtime. A runtime that cannot
    /// start leaves the session without it.
    pub async fn start(&self, start: WorkStart) {
        let WorkStart {
            background,
            automations,
        } = start;
        self.owned().background = background;
        if let Some(deps) = automations {
            self.start_automations(deps).await;
        }
    }

    /// Starts the automation runtime, unless one serves the session already, and serves its
    /// events. `None` when it cannot start.
    pub async fn start_automations(&self, deps: AutomationDeps) -> Option<Arc<SessionAutomations>> {
        if let Some(running) = self.automations() {
            return Some(running);
        }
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

    pub fn automations(&self) -> Option<Arc<SessionAutomations>> {
        self.owned().automations.clone()
    }

    pub fn plan_entry(&self) -> PlanEntry {
        self.0.plan_entry
    }

    /// A move into plan mode: as [`PlanEntry`] says, it suspends and stops the background
    /// tasks.
    pub async fn enter_plan(&self) -> Result<(), String> {
        if self.0.plan_entry == PlanEntry::Keep {
            return Ok(());
        }
        let background = self.owned().background.clone();
        let _transition = background
            .as_ref()
            .map(BackgroundTasks::suspend)
            .transpose()?;
        drain_work(background.as_ref()).await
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
    /// know a shutdown cuts it off; then the background tasks. The automation handles keep the
    /// final mirror for the save that follows. The background tasks' failure to stop is the
    /// error.
    pub async fn shutdown(&self, interrupt: impl FnOnce()) -> Result<(), String> {
        self.stop_automations().await;
        let Owned { background, .. } = std::mem::take(&mut *self.owned());
        self.0.subscribers.close();
        self.0.starts.close();
        if let Some(background) = &background {
            background.begin_shutdown();
        }
        interrupt();
        match &background {
            Some(background) => background.shutdown().await,
            None => Ok(()),
        }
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

/// Stops the background tasks.
pub(crate) async fn drain_work(background: Option<&BackgroundTasks>) -> Result<(), String> {
    match background {
        Some(background) => background.stop().await,
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use caudra_automation::request::AutomationRequest;
    use caudra_automation::snapshot::{ArmOrigin, FiringStatus, PauseSource};

    use super::*;
    use crate::StoredSession;
    use crate::automation::frontend::saved_controls;
    use crate::automation::http::{
        HttpAnswer, HttpCall, HttpClient, HttpError, HttpErrorKind, HttpFuture,
    };
    use crate::automation::testing::AutomationFixture;

    const MODEL: &str = "test/model";
    const GREETER: &str = "greeter";
    const ARMED_FIELDS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const LOG_BODY: &str = r#"await log("seen");"#;
    const FETCHER: &str = "fetcher";
    const FETCHER_FIELDS: &str =
        r#"triggers: [{ kind: "armed" }], network: ["https://api.example.com"]"#;
    const FETCH_THEN_DELIVER: &str = r#"await http({ method: "GET", url: "https://api.example.com/v1/items" });
await notify("late");
await message("late");"#;
    const OK_STATUS: u16 = 200;
    const UNANSWERED: &str = "the request was never answered";
    const NO_AUTOMATIONS: &str = "the session must start its automation runtime";
    const EVENTS_CLOSED: &str = "the subscription must stay open while the runtime serves";
    const NOT_SENT: &str = "the firing must send its request";
    const STOPPED_FIRST: &str =
        "the automation runtime and its events must stop before the front end interrupts its work";
    const STOPPED_FOR_GOOD: &str = "a stopped runtime must take no request and fire nothing";
    const CONTROLS_KEPT: &str = "the final save must keep the stopped runtime's last controls";
    const SAME_RUNTIMES: &str =
        "a start for the session it serves must keep its running automation runtime";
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
                background: None,
                automations: Some(fixture.deps(session_id, &[GREETER])),
            })
            .await;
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
                background: Some(background.clone()),
                automations: None,
            })
            .await;

            let mut interrupting = false;
            work.shutdown(|| interrupting = background.interrupting())
                .await
                .unwrap();

            assert!(interrupting, "{INTERRUPTED_FIRST}");
        });
    }

    /// A same-session respawn starts the session's work again on the runtime already serving it.
    #[test]
    fn a_second_start_for_the_same_session_keeps_its_automations() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            fixture.script(&fixture.user_scripts(), GREETER, ARMED_FIELDS, LOG_BODY);
            let session_id = fixture.session_id();
            let work =
                SessionRuntimes::new(session_id, PlanEntry::Keep, SaveResponder::Subscribers);
            let start = || WorkStart {
                background: None,
                automations: Some(fixture.deps(session_id, &[GREETER])),
            };
            work.start(start()).await;
            let automations = work.automations().expect(NO_AUTOMATIONS);

            work.start(start()).await;

            let kept = work.automations().expect(NO_AUTOMATIONS);
            assert!(Arc::ptr_eq(&automations, &kept), "{SAME_RUNTIMES}");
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
                background: None,
                automations: Some(AutomationDeps {
                    http: Some(Arc::new(HeldHttp(sent))),
                    ..fixture.deps(session_id, &[FETCHER])
                }),
            })
            .await;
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
                background: None,
                automations: Some(fixture.deps(session.id, &[])),
            })
            .await;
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
                background: None,
                automations: Some(fixture.deps(session_id, &[])),
            })
            .await;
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
