//! One execution attempt of a workflow run. The engine blocks a thread and
//! every call the script starts crosses a channel to the async driver, which
//! owns the run's durable state for this epoch. The engine keeps the script's
//! journal in `script_runs`; the driver keeps the run row and the inspector's
//! call ledger. Every write the driver issues is conditional on the epoch it
//! started under, so once a pause, stop, or shutdown has committed the next
//! epoch the store refuses whatever the attempt still had in flight.

use crate::background_reminder::RuntimeHealth;
use arc_swap::ArcSwap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use caudra_decision::DecisionError;
use caudra_providers::ModelPurpose;
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, Task, WorkflowRunId, canonical_slug};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::workflow::{
    WorkflowCallFinish, WorkflowCallKind, WorkflowCallStart, WorkflowEventKind, WorkflowRunPatch,
    WorkflowUpdate,
};
use caudra_workflow::{
    AgentRequest, AgentResult, AgentRosterEntry, CallKey, CallKind, CapabilityMode,
    DecisionRequest, DecisionResult, HostError, HostReply, HostRequest, LogLine, MAX_PHASE_HISTORY,
    ModelJob, PhaseRecord, Program, RosterState, RunParams, RunSnapshot, RunStatus, WorkflowError,
    WorkflowEvent, WorkflowHost, WorkflowOutcome, request_hash,
};
use flume::{Receiver, Sender};
use futures_lite::future;
use serde_json::{Value, json};
use tracing::{info, warn};
use workcell_js_runtime::{Journal, StopHandle};

use super::manager::{CALL_LABEL_FIELD, CALL_NAME_FIELD};
use super::state::{Published, now_secs, publish, snapshot_from_row, stored_status};
use super::store::WorkflowStore;
use crate::agent::subagent::{TaskIdentity, TaskModel};
use crate::agent::task_runner::{ModeResolver, TaskOutcome, TaskRequest, TaskRunner};
use crate::cancel::{CancelToken, CancelTrigger};
use crate::decisions::{DecisionContext, DecisionFeature, Decisions};
use crate::script_journal::{ScriptJournalError, StoredJournal};
use crate::session::EnvelopeSender;
use crate::subagent_history::{SubagentHistoryLease, SubagentTaskMode};
use crate::types::{AgentEvent, EventSender, WORKFLOW_EVENT_RUN_ID, WorkflowProvenance};

const AGENT_LABEL_PREFIX: &str = "agent-";
const TASK_ID_SEPARATOR: &str = "-";
const CALL_ID_SEPARATOR: &str = ":";
const CANCELLED_CALL_ERROR: &str = "cancelled";
const AGENT_FAILED_PREFIX: &str = "agent failed: ";
const RUN_ROW_MISSING: &str = "workflow run row disappeared";
const ENGINE_LOST: &str = "workflow engine stopped without reporting an outcome";
const JOURNAL_UNAVAILABLE: &str = "the workflow journal could not be opened";
pub(super) const DECISION_UNAVAILABLE: &str = "workflow decisions require an active decision endpoint; add one with `caudra auth login --decision`";
const DECISION_TIMEOUT: &str = "workflow decision deadline exceeded";
const DECISION_FAILED: &str = "workflow decision engine failed";
const DECISION_INVALID: &str = "workflow decision response was invalid";
const DECISION_REJECTED: &str = "workflow decision request was rejected";
const DECISION_REFUSED: &str = "workflow decision was refused by the engine";
const REDACTED_FIELD: &str = "redacted";
const SCRATCH_CONTENT_FIELD: &str = "content";

/// What every attempt shares with the runtime that launched it.
#[derive(Clone)]
pub(super) struct RunEnv {
    pub store: WorkflowStore,
    pub state_dir: StateDir,
    pub session_id: SessionId,
    pub decisions: Option<Decisions>,
    pub project: String,
    pub runner: Arc<dyn TaskRunner>,
    pub events: EnvelopeSender,
    pub mode: ModeResolver,
    pub published: Published,
    pub health: Arc<ArcSwap<RuntimeHealth>>,
}

/// The immutable inputs of one attempt: the script the row holds, ready to
/// run, and its args. What earlier attempts committed is in the run's journal.
pub(super) struct RunSpec {
    pub program: Program,
    pub args: Value,
}

/// Ends an attempt early. `status` is committed under the next epoch before
/// anything is cancelled; `reply` answers once the engine and every agent the
/// attempt started have stopped.
pub(super) struct Interrupt {
    pub status: RunStatus,
    pub reply: Sender<RunSnapshot>,
}

pub(super) struct ActiveRun {
    pub control: Sender<Interrupt>,
    pub task: smol::Task<()>,
    admission: CancelTrigger,
}

impl ActiveRun {
    pub async fn interrupt(self, status: RunStatus) -> Option<RunSnapshot> {
        let Self {
            control,
            task,
            admission,
        } = self;
        let (reply, answer) = flume::bounded(1);
        let _ = control.send_async(Interrupt { status, reply }).await;
        admission.cancel();
        drop(control);
        task.await;
        answer.try_recv().ok()
    }
}

enum HostCommand {
    Start(Vec<(CallKey, HostRequest)>),
    Phase { title: String, reply: Sender<()> },
    Log { message: String, reply: Sender<()> },
    Watch(StopHandle),
    Finished(WorkflowOutcome),
}

/// The engine's view of the host. Calls ship to the driver and their replies
/// come back on their own channel; the driver closes it when the attempt is
/// interrupted, which the engine sees as cancellation.
struct HostAdapter {
    commands: Sender<HostCommand>,
    replies: Receiver<(CallKey, HostReply)>,
}

impl HostAdapter {
    fn ask(&self, command: impl FnOnce(Sender<()>) -> HostCommand) {
        let (reply, answer) = flume::bounded(1);
        if self.commands.send(command(reply)).is_ok() {
            let _ = answer.recv();
        }
    }
}

impl WorkflowHost for HostAdapter {
    fn start(&self, calls: Vec<(CallKey, HostRequest)>) {
        let _ = self.commands.send(HostCommand::Start(calls));
    }

    fn next(&self) -> Option<(CallKey, HostReply)> {
        self.replies.recv().ok()
    }

    fn phase(&self, title: &str) {
        self.ask(|reply| HostCommand::Phase {
            title: title.to_owned(),
            reply,
        });
    }

    fn log(&self, message: &str) {
        self.ask(|reply| HostCommand::Log {
            message: message.to_owned(),
            reply,
        });
    }

    fn watch(&self, stop: StopHandle) {
        let _ = self.commands.send(HostCommand::Watch(stop));
    }
}

struct AgentDone {
    key: CallKey,
    outcome: TaskOutcome,
}

enum CallDone {
    Agent(AgentDone),
    Decision {
        key: CallKey,
        result: Result<DecisionResult, HostError>,
        duration_ms: u64,
    },
}

enum Event {
    Host(Result<HostCommand, flume::RecvError>),
    Control(Result<Interrupt, flume::RecvError>),
    Done(CallDone),
}

pub(super) fn launch(
    env: RunEnv,
    snapshot: RunSnapshot,
    spec: RunSpec,
    root: &CancelToken,
) -> ActiveRun {
    let (trigger, cancel) = root.child();
    let (admission, admission_cancel) = cancel.child();
    let (commands, host_rx) = flume::unbounded();
    let (replies, replies_rx) = flume::unbounded();
    let (control, control_rx) = flume::unbounded();
    let host = Arc::new(HostAdapter {
        commands: commands.clone(),
        replies: replies_rx,
    });
    let agent_budget = snapshot.agent_budget;
    let state_dir = env.state_dir.clone();
    let session_id = env.session_id;
    let run_id = snapshot.run_id.clone();
    let engine = smol::unblock(move || {
        let RunSpec { program, args } = spec;
        let outcome = match open_journal(&state_dir, session_id, &run_id, &program) {
            Ok((sink, journal)) => program.run(RunParams {
                args,
                journal,
                sink,
                host,
                agent_budget,
            }),
            Err(error) => {
                warn!(run_id, %error, "{JOURNAL_UNAVAILABLE}");
                WorkflowOutcome::Failed(format!("{JOURNAL_UNAVAILABLE}: {error}"))
            }
        };
        let _ = commands.send(HostCommand::Finished(outcome));
    });
    let (done_tx, done_rx) = flume::unbounded();
    let driver = Driver {
        epoch: snapshot.execution_epoch,
        env,
        snapshot,
        cancel,
        admission_cancel,
        trigger: Some(trigger),
        done_tx,
        replies: Some(replies),
        stop: None,
        in_flight: 0,
        engine_done: false,
        preempted: false,
        waiters: Vec::new(),
    };
    let task = smol::spawn(async move {
        driver.drive(host_rx, control_rx, done_rx).await;
        engine.await;
    });
    ActiveRun {
        control,
        task,
        admission,
    }
}

/// The run's journal: the one an earlier attempt stored, else a new one. A run
/// whose journal a trim removed, or that never reached its first write, starts
/// over.
fn open_journal(
    state_dir: &StateDir,
    session_id: SessionId,
    run_id: &str,
    program: &Program,
) -> Result<(StoredJournal, Journal), ScriptJournalError> {
    let database = SessionDatabase::open(state_dir)?;
    if database.load_script_run(run_id)?.is_some() {
        return StoredJournal::resume(database, run_id.to_owned());
    }
    let start_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        });
    let start = program.start_record(fastrand::u64(..), start_unix_ms);
    StoredJournal::begin(
        database,
        run_id.to_owned(),
        session_id,
        Some(run_id.to_owned()),
        None,
        start,
    )
}

struct Driver {
    env: RunEnv,
    /// The working copy; `revision` follows every applied write.
    snapshot: RunSnapshot,
    /// The epoch this attempt runs under. Never bumped here: the interrupt
    /// commit moves the row past it, and that is what makes later writes stale.
    epoch: u64,
    cancel: CancelToken,
    admission_cancel: CancelToken,
    trigger: Option<CancelTrigger>,
    done_tx: Sender<CallDone>,
    /// Where finished calls go to the engine; `None` once interrupted.
    replies: Option<Sender<(CallKey, HostReply)>>,
    stop: Option<StopHandle>,
    in_flight: usize,
    engine_done: bool,
    /// The row moved past this attempt's epoch; nothing more will be written.
    preempted: bool,
    waiters: Vec<Sender<RunSnapshot>>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        if self.env.published.state.load().runs.iter().any(|run| {
            run.run_id == self.snapshot.run_id
                && run.execution_epoch == self.epoch
                && run.status == RunStatus::Active
        }) {
            self.env.health.store(Arc::new(RuntimeHealth::Unavailable));
        }
    }
}

impl Driver {
    async fn drive(
        mut self,
        host_rx: Receiver<HostCommand>,
        control_rx: Receiver<Interrupt>,
        done_rx: Receiver<CallDone>,
    ) {
        let mut host_rx = Some(host_rx);
        let mut control_rx = Some(control_rx);
        while !(self.engine_done && self.in_flight == 0) {
            if let Some(interrupt) = control_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                self.interrupt(interrupt).await;
                continue;
            }
            let event = future::race(
                future::race(
                    async { Event::Host(recv_or_pending(host_rx.as_ref()).await) },
                    async { Event::Control(recv_or_pending(control_rx.as_ref()).await) },
                ),
                async {
                    match done_rx.recv_async().await {
                        Ok(done) => Event::Done(done),
                        Err(_) => future::pending().await,
                    }
                },
            )
            .await;
            match event {
                Event::Host(Ok(command)) => self.handle_host(command).await,
                Event::Host(Err(_)) => {
                    host_rx = None;
                    if !self.engine_done {
                        self.finish(WorkflowOutcome::Failed(ENGINE_LOST.to_owned()))
                            .await;
                    }
                }
                Event::Control(Ok(interrupt)) => self.interrupt(interrupt).await,
                Event::Control(Err(_)) => control_rx = None,
                Event::Done(CallDone::Agent(done)) => self.agent_done(done).await,
                Event::Done(CallDone::Decision {
                    key,
                    result,
                    duration_ms,
                }) => {
                    self.decision_done(key, result, duration_ms).await;
                }
            }
        }
        if let Some(control_rx) = control_rx.take() {
            self.waiters
                .extend(control_rx.try_iter().map(|interrupt| interrupt.reply));
        }
        if let Err(error) = self.reload().await {
            warn!(run_id = %self.snapshot.run_id, %error, "workflow run could not be reread after its attempt");
            return;
        }
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(self.snapshot.clone());
        }
    }

    async fn handle_host(&mut self, command: HostCommand) {
        match command {
            HostCommand::Start(calls) => self.start(calls).await,
            HostCommand::Phase { title, reply } => {
                self.set_phase(title).await;
                let _ = reply.send(());
            }
            HostCommand::Log { message, reply } => {
                self.log(message).await;
                let _ = reply.send(());
            }
            HostCommand::Watch(stop) => {
                if self.trigger.is_none() {
                    stop.stop();
                }
                self.stop = Some(stop);
            }
            HostCommand::Finished(outcome) => self.finish(outcome).await,
        }
    }

    /// Starts what one step of the script made. Its agents are admitted as
    /// one batch; every call is answered exactly once, here or when it ends.
    async fn start(&mut self, calls: Vec<(CallKey, HostRequest)>) {
        let mut agents = Vec::new();
        let mut others = Vec::new();
        for (key, request) in calls {
            match request {
                HostRequest::Agent(request) => agents.push((key, request)),
                other => others.push((key, other)),
            }
        }
        if !agents.is_empty() {
            self.admit(agents).await;
        }
        for (key, request) in others {
            match request {
                HostRequest::Decision { request, label } => {
                    if let Err(error) = self.admit_decision(key, request, &label).await {
                        self.reply(key, Err(error));
                    }
                }
                HostRequest::ScratchFile { name, content } => {
                    let written = self.scratch(key, &name, &content).await;
                    self.reply(key, written.map(Value::String));
                }
                HostRequest::Agent(_) => {}
            }
        }
    }

    fn reply(&self, key: CallKey, reply: HostReply) {
        if let Some(replies) = &self.replies {
            let _ = replies.send((key, reply));
        }
    }

    /// Stores the engine's label and the request hash, never the state or the questions.
    async fn admit_decision(
        &mut self,
        key: CallKey,
        request: DecisionRequest,
        label: &str,
    ) -> Result<(), HostError> {
        if self.preempted || self.cancel.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        request.validate()?;
        let decisions = self
            .env
            .decisions
            .clone()
            .ok_or_else(|| HostError::Failed(DECISION_UNAVAILABLE.to_owned()))?;
        self.env
            .store
            .start_call(WorkflowCallStart {
                run_id: self.snapshot.run_id.clone(),
                call_key: key.0,
                kind: WorkflowCallKind::Decision,
                request_hash: request_hash(&json!(request)),
                request: json!({ REDACTED_FIELD: true, CALL_LABEL_FIELD: label }).to_string(),
                task_id: None,
            })
            .await
            .map_err(host_failure)?;
        let context = DecisionContext {
            project: Some(self.env.project.clone()),
            meta: json!({
                "workflow_name": self.snapshot.workflow_name,
                "run_id": self.snapshot.run_id,
                "call_key": key.0,
            }),
        };
        let cancel = self.cancel.clone();
        let done = self.done_tx.clone();
        self.in_flight += 1;
        smol::spawn(async move {
            let (result, duration_ms) = match cancel
                .race(decisions.scripted(DecisionFeature::Workflow, &request, &context))
                .await
            {
                Ok(outcome) => {
                    let result = outcome
                        .result
                        .map_err(decision_failure)
                        .and_then(|response| {
                            Ok(DecisionResult {
                                answers: serde_json::to_value(response.answers)
                                    .map_err(|_| HostError::Failed(DECISION_INVALID.to_owned()))?,
                                model: response.model,
                            })
                        });
                    (result, outcome.latency_ms)
                }
                Err(_) => (Err(HostError::Cancelled), 0),
            };
            let _ = done.send(CallDone::Decision {
                key,
                result,
                duration_ms,
            });
        })
        .detach();
        Ok(())
    }

    async fn decision_done(
        &mut self,
        key: CallKey,
        mut result: Result<DecisionResult, HostError>,
        duration_ms: u64,
    ) {
        self.in_flight -= 1;
        if self.preempted || self.cancel.is_cancelled() {
            result = Err(HostError::Cancelled);
        }
        let finish = WorkflowCallFinish {
            result: result.as_ref().ok().map(json_text),
            error: result.as_ref().err().map(ToString::to_string),
            duration_ms,
            ..WorkflowCallFinish::default()
        };
        if let Err(error) = self
            .env
            .store
            .finish_call(self.snapshot.run_id.clone(), key.0, finish)
            .await
        {
            result = Err(host_failure(error));
        }
        self.reply(key, result.map(|result| json!(result)));
    }

    /// Reserves budget for the whole batch, records each call as started, and
    /// launches them. A batch the budget cannot hold admits nothing.
    async fn admit(&mut self, agents: Vec<(CallKey, AgentRequest)>) {
        let reserved = match self.reserve(&agents).await {
            Ok(reserved) => reserved,
            Err(error) => {
                for (key, _) in &agents {
                    self.reply(*key, Err(error.clone()));
                }
                return;
            }
        };
        let kind = if reserved.len() == 1 {
            CallKind::Agent
        } else {
            CallKind::Parallel
        };
        for ((key, request), lease) in agents.into_iter().zip(reserved) {
            let request_value = json!(request);
            let started = self
                .env
                .store
                .start_call(WorkflowCallStart {
                    run_id: self.snapshot.run_id.clone(),
                    call_key: key.0,
                    kind: stored_call_kind(kind),
                    request_hash: request_hash(&request_value),
                    request: request_value.to_string(),
                    task_id: Some(lease.task_id().to_owned()),
                })
                .await
                .map_err(host_failure);
            match started {
                Ok(()) if !self.admission_cancel.is_cancelled() => {
                    self.spawn_agent(key, &request, TaskIdentity::Reserved(lease));
                }
                Ok(()) => self.reply(key, Err(HostError::Cancelled)),
                Err(error) => self.reply(key, Err(error)),
            }
        }
        self.publish();
    }

    /// One task lease per agent, reusing the task an earlier attempt gave the
    /// same call, with the budget and the roster committed for all of them.
    async fn reserve(
        &mut self,
        agents: &[(CallKey, AgentRequest)],
    ) -> Result<Vec<SubagentHistoryLease>, HostError> {
        if self.preempted || self.admission_cancel.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        let count = u32::try_from(agents.len()).map_err(|_| HostError::BudgetExhausted)?;
        let admitted = self
            .snapshot
            .usage
            .agents_admitted
            .checked_add(count)
            .filter(|admitted| *admitted <= self.snapshot.agent_budget)
            .ok_or(HostError::BudgetExhausted)?;
        let mut reserved = Vec::with_capacity(agents.len());
        for (key, request) in agents {
            let stored = self
                .env
                .store
                .load_call(self.snapshot.run_id.clone(), key.0)
                .await
                .map_err(host_failure)?;
            let previous = stored
                .as_ref()
                .and_then(|call| call.task_id.as_deref())
                .or_else(|| {
                    self.snapshot
                        .roster
                        .iter()
                        .find(|entry| entry.call_key == key.0)
                        .and_then(|entry| entry.task_id.as_deref())
                });
            let previous = previous.map(str::to_owned);
            let label = label_of(*key, request);
            let runner = Arc::clone(&self.env.runner);
            let cancel = self.admission_cancel.clone();
            let lease = smol::unblock(move || {
                runner.reserve_task_cancellable(previous.as_deref(), &label, &cancel)
            })
            .await;
            if self.admission_cancel.is_cancelled() {
                return Err(HostError::Cancelled);
            }
            reserved.push(lease.map_err(HostError::Failed)?);
        }
        self.snapshot.usage.agents_admitted = admitted;
        for ((key, request), lease) in agents.iter().zip(&reserved) {
            self.roster_upsert(AgentRosterEntry {
                call_key: key.0,
                label: label_of(*key, request),
                phase: request
                    .phase
                    .clone()
                    .or_else(|| self.snapshot.phase.clone()),
                task_id: Some(lease.task_id().to_owned()),
                state: RosterState::Running,
                tokens_used: 0,
                duration_ms: 0,
            });
        }
        let applied = self
            .commit(WorkflowRunPatch {
                agents_admitted: Some(u64::from(admitted)),
                usage: Some(json_text(&self.snapshot.usage)),
                roster: Some(json_text(&self.snapshot.roster)),
                ..WorkflowRunPatch::default()
            })
            .await
            .map_err(host_failure)?;
        if !applied || self.admission_cancel.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        Ok(reserved)
    }

    fn spawn_agent(&mut self, key: CallKey, request: &AgentRequest, task: TaskIdentity) {
        let (trigger, cancel) = self.cancel.child();
        let provenance = self.provenance(key.0, request.phase.clone());
        let task_request = TaskRequest {
            prompt: Some(request.prompt.clone()),
            label: label_of(key, request),
            task,
            mode: Some(match request.capability_mode {
                CapabilityMode::ReadOnly => SubagentTaskMode::Plan,
                CapabilityMode::Build => SubagentTaskMode::Build,
            }),
            profile: request.profile.clone(),
            model: TaskModel {
                job: request.model_job.and_then(model_purpose),
                ..TaskModel::default()
            },
            output_schema: request.output_schema.clone(),
            call_id: format!("{}{CALL_ID_SEPARATOR}{}", self.snapshot.run_id, key.0),
            provenance: Some(provenance.clone()),
        };
        let events = EventSender::new(self.env.events.clone(), WORKFLOW_EVENT_RUN_ID)
            .with_workflow(provenance);
        let runner = Arc::clone(&self.env.runner);
        let done = self.done_tx.clone();
        self.in_flight += 1;
        smol::spawn(async move {
            let outcome = runner.run(task_request, cancel, events).await;
            drop(trigger);
            let _ = done.send(CallDone::Agent(AgentDone { key, outcome }));
        })
        .detach();
    }

    /// A cancelled agent and one that never opened a session leave a failed
    /// call the next attempt retries; anything that ran is journaled as its
    /// `AgentResult`, success or not, so replay returns exactly what the
    /// script saw.
    async fn agent_done(&mut self, done: AgentDone) {
        self.in_flight -= 1;
        let AgentDone { key, outcome } = done;
        let run_id = self.snapshot.run_id.clone();
        let mut finish = WorkflowCallFinish {
            task_id: outcome.task_id.clone(),
            tokens_used: outcome.tokens_used,
            duration_ms: outcome.duration_ms,
            ..WorkflowCallFinish::default()
        };
        let mut result = match &outcome.error {
            Some(_) if outcome.cancelled => {
                finish.error = Some(CANCELLED_CALL_ERROR.to_owned());
                Err(HostError::Cancelled)
            }
            Some(error) if outcome.task_id.is_none() => {
                finish.error = Some(error.clone());
                Err(HostError::Failed(format!("{AGENT_FAILED_PREFIX}{error}")))
            }
            _ => {
                let result = AgentResult {
                    agent_id: outcome
                        .task_id
                        .clone()
                        .unwrap_or_else(|| task_id(&run_id, key)),
                    success: outcome.success,
                    output: outcome.output.clone(),
                    cancelled: false,
                    tokens_used: outcome.tokens_used,
                    duration_ms: outcome.duration_ms,
                };
                finish.result = Some(json_text(&result));
                Ok(result)
            }
        };
        if let Some(error) = &outcome.error {
            self.log(format!("{}: {error}", label_in_roster(&self.snapshot, key)))
                .await;
        }
        if let Err(error) = self.env.store.finish_call(run_id, key.0, finish).await {
            warn!(run_id = %self.snapshot.run_id, call_key = key.0, %error, "workflow call could not be journaled");
            result = Err(host_failure(error));
        }
        self.roster_finish(key, &outcome, &result);
        self.snapshot.usage.tokens_used += outcome.tokens_used;
        match self
            .commit(WorkflowRunPatch {
                usage: Some(json_text(&self.snapshot.usage)),
                roster: Some(json_text(&self.snapshot.roster)),
                ..WorkflowRunPatch::default()
            })
            .await
        {
            Ok(true) => self.publish(),
            Ok(false) => result = Err(HostError::Cancelled),
            Err(error) => {
                warn!(run_id = %self.snapshot.run_id, %error, "workflow usage could not be stored");
                result = Err(host_failure(error));
            }
        }
        self.reply(key, result.map(|result| json!(result)));
    }

    async fn set_phase(&mut self, title: String) {
        if self.preempted {
            return;
        }
        self.snapshot.phase = Some(title.clone());
        match self
            .commit(WorkflowRunPatch {
                phase: Some(self.snapshot.phase.clone()),
                ..WorkflowRunPatch::default()
            })
            .await
        {
            Ok(true) => {
                if self.snapshot.phase_history.len() >= MAX_PHASE_HISTORY {
                    self.snapshot.phase_history.remove(0);
                }
                self.snapshot.phase_history.push(PhaseRecord {
                    title: title.clone(),
                    started_at: now_secs(),
                });
                self.record_event(WorkflowEventKind::Phase, title).await;
                self.publish();
            }
            Ok(false) => {}
            Err(error) => {
                warn!(run_id = %self.snapshot.run_id, %error, "workflow phase could not be stored");
            }
        }
    }

    async fn log(&mut self, message: String) {
        let at = now_secs();
        self.snapshot.push_log(LogLine {
            at,
            message: message.clone(),
        });
        if !self.preempted {
            self.record_event(WorkflowEventKind::Log, message.clone())
                .await;
        }
        publish(&self.env.published, &self.snapshot);
        self.emit(WorkflowEvent::Log {
            run_id: self.snapshot.run_id.clone(),
            revision: self.snapshot.revision,
            at,
            message,
        });
    }

    /// The timeline is a view, so a row it cannot keep is a warning rather
    /// than a failed run.
    async fn record_event(&self, kind: WorkflowEventKind, text: String) {
        if let Err(error) = self
            .env
            .store
            .append_event(self.snapshot.run_id.clone(), kind, text)
            .await
        {
            warn!(run_id = %self.snapshot.run_id, %kind, %error, "workflow timeline row could not be stored");
        }
    }

    async fn scratch(
        &mut self,
        key: CallKey,
        name: &str,
        content: &str,
    ) -> Result<String, HostError> {
        if self.preempted || self.cancel.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        let run_id = self.snapshot.run_id.clone();
        let request = json!({ CALL_NAME_FIELD: name, SCRATCH_CONTENT_FIELD: content });
        self.env
            .store
            .start_call(WorkflowCallStart {
                run_id: run_id.clone(),
                call_key: key.0,
                kind: WorkflowCallKind::ScratchFile,
                request_hash: request_hash(&request),
                request: request.to_string(),
                task_id: None,
            })
            .await
            .map_err(scratch_failure)?;
        let path = self
            .env
            .store
            .write_scratch(run_id.clone(), name.to_owned(), content.to_owned())
            .await
            .map_err(scratch_failure)?
            .to_string_lossy()
            .into_owned();
        self.env
            .store
            .finish_call(
                run_id,
                key.0,
                WorkflowCallFinish {
                    result: Some(Value::String(path.clone()).to_string()),
                    ..WorkflowCallFinish::default()
                },
            )
            .await
            .map_err(scratch_failure)?;
        Ok(path)
    }

    async fn finish(&mut self, outcome: WorkflowOutcome) {
        self.engine_done = true;
        info!(run_id = %self.snapshot.run_id, epoch = self.epoch, ?outcome, "workflow attempt ended");
        let mut patch = WorkflowRunPatch {
            outbox_pending: Some(true),
            ..WorkflowRunPatch::default()
        };
        let status = match outcome {
            WorkflowOutcome::Completed(value) => {
                patch.result = Some(Some(value.to_string()));
                self.snapshot.result = Some(value);
                RunStatus::Completed
            }
            WorkflowOutcome::Paused { kind, message } => {
                patch.pause_kind = Some(Some(kind.to_string()));
                patch.pause_message = Some(Some(message.clone()));
                self.snapshot.pause_kind = Some(kind.to_string());
                self.snapshot.pause_message = Some(message);
                RunStatus::Paused
            }
            WorkflowOutcome::Failed(error) => {
                patch.error = Some(Some(error.clone()));
                self.snapshot.error = Some(error);
                RunStatus::Failed
            }
            WorkflowOutcome::Cancelled => RunStatus::Cancelled,
            WorkflowOutcome::BudgetLimited => RunStatus::BudgetLimited,
        };
        patch.status = Some(stored_status(status));
        self.snapshot.status = status;
        self.snapshot.outbox_pending = true;
        match self.commit(patch).await {
            Ok(true) => self.publish(),
            Ok(false) => {}
            Err(error) => {
                warn!(run_id = %self.snapshot.run_id, %error, "workflow outcome could not be stored");
            }
        }
    }

    async fn interrupt(&mut self, interrupt: Interrupt) {
        self.waiters.push(interrupt.reply);
        if self.snapshot.status == RunStatus::Active && !self.preempted {
            let next_epoch = self.epoch + 1;
            self.snapshot.status = interrupt.status;
            self.snapshot.execution_epoch = next_epoch;
            self.snapshot.outbox_pending = true;
            for entry in &mut self.snapshot.roster {
                if entry.state == RosterState::Running {
                    entry.state = RosterState::Cancelled;
                }
            }
            match self
                .commit(WorkflowRunPatch {
                    status: Some(stored_status(interrupt.status)),
                    execution_epoch: Some(next_epoch),
                    roster: Some(json_text(&self.snapshot.roster)),
                    outbox_pending: Some(true),
                    ..WorkflowRunPatch::default()
                })
                .await
            {
                Ok(true) => {
                    self.preempted = true;
                    self.publish();
                }
                Ok(false) => {}
                Err(error) => {
                    warn!(run_id = %self.snapshot.run_id, %error, "workflow interrupt could not be stored");
                }
            }
        }
        drop(self.trigger.take());
        self.replies = None;
        if let Some(stop) = &self.stop {
            stop.stop();
        }
    }

    /// Applies `patch` under this attempt's epoch. `false` means the row has
    /// moved on, in which case the working copy is refreshed from it.
    async fn commit(&mut self, patch: WorkflowRunPatch) -> Result<bool, WorkflowError> {
        let update = self
            .env
            .store
            .update_run(
                self.snapshot.run_id.clone(),
                self.snapshot.revision,
                self.epoch,
                patch,
            )
            .await
            .inspect_err(|_| self.env.health.store(Arc::new(RuntimeHealth::Unavailable)))?;
        match update {
            WorkflowUpdate::Applied { revision } => {
                self.snapshot.revision = revision;
                self.snapshot.updated_at = now_secs();
                Ok(true)
            }
            WorkflowUpdate::Stale => {
                self.preempted = true;
                self.reload().await?;
                Ok(false)
            }
        }
    }

    /// Refreshes the working copy from the row. Only the read model is
    /// updated: whoever moved the row past this attempt already announced it.
    async fn reload(&mut self) -> Result<(), WorkflowError> {
        let row = self
            .env
            .store
            .load_run(self.snapshot.run_id.clone())
            .await
            .and_then(|row| row.ok_or_else(|| WorkflowError::Internal(RUN_ROW_MISSING.to_owned())))
            .inspect_err(|_| self.env.health.store(Arc::new(RuntimeHealth::Unavailable)))?;
        let logs = std::mem::take(&mut self.snapshot.logs);
        let phase_history = std::mem::take(&mut self.snapshot.phase_history);
        self.snapshot = snapshot_from_row(&row);
        self.snapshot.logs = logs;
        self.snapshot.phase_history = phase_history;
        publish(&self.env.published, &self.snapshot);
        Ok(())
    }

    fn roster_upsert(&mut self, entry: AgentRosterEntry) {
        match self
            .snapshot
            .roster
            .iter_mut()
            .find(|existing| existing.call_key == entry.call_key)
        {
            Some(existing) => *existing = entry,
            None => self.snapshot.roster.push(entry),
        }
    }

    fn roster_finish(
        &mut self,
        key: CallKey,
        outcome: &TaskOutcome,
        result: &Result<AgentResult, HostError>,
    ) {
        let Some(entry) = self
            .snapshot
            .roster
            .iter_mut()
            .find(|entry| entry.call_key == key.0)
        else {
            return;
        };
        entry.state = match result {
            Ok(result) if result.success => RosterState::Completed,
            Ok(_) | Err(HostError::Failed(_) | HostError::Scratch(_)) => RosterState::Failed,
            Err(HostError::Cancelled | HostError::BudgetExhausted) => RosterState::Cancelled,
        };
        entry.tokens_used = outcome.tokens_used;
        entry.duration_ms = outcome.duration_ms;
        if outcome.task_id.is_some() {
            entry.task_id.clone_from(&outcome.task_id);
        }
    }

    fn provenance(&self, call_key: u64, phase: Option<String>) -> WorkflowProvenance {
        WorkflowProvenance {
            run_id: self.snapshot.run_id.clone(),
            epoch: self.epoch,
            call_key,
            phase: phase.or_else(|| self.snapshot.phase.clone()),
        }
    }

    fn publish(&self) {
        publish(&self.env.published, &self.snapshot);
        self.emit(WorkflowEvent::Snapshot(Box::new(self.snapshot.clone())));
    }

    fn emit(&self, event: WorkflowEvent) {
        EventSender::new(self.env.events.clone(), WORKFLOW_EVENT_RUN_ID)
            .with_workflow(self.provenance(0, None))
            .try_send(AgentEvent::Workflow(Box::new(event)));
    }
}

async fn recv_or_pending<T>(rx: Option<&Receiver<T>>) -> Result<T, flume::RecvError> {
    match rx {
        Some(rx) => rx.recv_async().await,
        None => future::pending().await,
    }
}

/// The job a script asked for, as a routing purpose. `subagent` is how a script
/// says "however subagents are configured here", which is the absence of an
/// override rather than a binding that would resolve to itself.
fn model_purpose(job: ModelJob) -> Option<ModelPurpose> {
    match job {
        ModelJob::Chat => Some(ModelPurpose::Chat),
        ModelJob::Plan => Some(ModelPurpose::Plan),
        ModelJob::Fast => Some(ModelPurpose::Fast),
        ModelJob::Best => Some(ModelPurpose::Best),
        ModelJob::Subagent => None,
    }
}

fn label_of(key: CallKey, request: &AgentRequest) -> String {
    request
        .label
        .clone()
        .unwrap_or_else(|| format!("{AGENT_LABEL_PREFIX}{}", key.0))
}

fn label_in_roster(snapshot: &RunSnapshot, key: CallKey) -> String {
    snapshot
        .roster
        .iter()
        .find(|entry| entry.call_key == key.0)
        .map_or_else(
            || format!("{AGENT_LABEL_PREFIX}{}", key.0),
            |entry| entry.label.clone(),
        )
}

/// The task id of an agent that never got one of its own, after its run.
pub(super) fn task_id(run_id: &str, key: CallKey) -> String {
    let run = run_id.parse::<WorkflowRunId>();
    let body = run.as_ref().map_or(run_id, WorkflowRunId::body);
    canonical_slug::<Task>(&format!("{body}{TASK_ID_SEPARATOR}{}", key.0))
}

fn stored_call_kind(kind: CallKind) -> WorkflowCallKind {
    match kind {
        CallKind::Agent => WorkflowCallKind::Agent,
        CallKind::Parallel => WorkflowCallKind::Parallel,
        CallKind::ScratchFile => WorkflowCallKind::ScratchFile,
        CallKind::Decision => WorkflowCallKind::Decision,
    }
}

fn json_text<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .map(|value| value.to_string())
        .unwrap_or_else(|_| Value::Null.to_string())
}

fn host_failure(error: WorkflowError) -> HostError {
    HostError::Failed(error.to_string())
}

fn decision_failure(error: DecisionError) -> HostError {
    let message = match error {
        DecisionError::Unreachable | DecisionError::Http { .. } => DECISION_FAILED,
        DecisionError::Timeout => DECISION_TIMEOUT,
        DecisionError::Invalid(_) => DECISION_INVALID,
        DecisionError::Rejected(_) => DECISION_REJECTED,
        DecisionError::Refused => DECISION_REFUSED,
    };
    HostError::Failed(message.to_owned())
}

fn scratch_failure(error: WorkflowError) -> HostError {
    HostError::Scratch(error.to_string())
}

#[cfg(test)]
mod tests {
    use caudra_workflow::RunStatus;
    use futures_lite::future::poll_once;
    use test_case::test_case;

    use crate::cancel::CancelToken;

    use super::{ActiveRun, ModelJob, ModelPurpose, model_purpose};

    #[test_case(RunStatus::Paused; "pause")]
    #[test_case(RunStatus::Cancelled; "stop")]
    #[test_case(RunStatus::Interrupted; "shutdown")]
    fn queued_interrupt_disconnects_when_driver_exits_without_receiving(status: RunStatus) {
        smol::block_on(async {
            let (control, receiver) = flume::unbounded();
            let queued = receiver.clone();
            let (release, finish) = flume::bounded(1);
            let task = smol::spawn(async move {
                finish.recv_async().await.unwrap();
                assert_eq!(receiver.len(), 1);
                drop(receiver);
            });
            let (admission, cancel) = CancelToken::new();
            let active = ActiveRun {
                control,
                task,
                admission,
            };
            let mut interrupt = Box::pin(active.interrupt(status));
            assert!(poll_once(&mut interrupt).await.is_none());
            assert_eq!(queued.len(), 1);
            assert!(cancel.is_cancelled());
            drop(queued);
            release.send(()).unwrap();
            assert!(interrupt.await.is_none());
        });
    }

    /// The `subagent` case is the one worth pinning: it must resolve to no
    /// override, not to a purpose that would route a subagent to itself.
    #[test_case(ModelJob::Chat => Some(ModelPurpose::Chat); "chat")]
    #[test_case(ModelJob::Plan => Some(ModelPurpose::Plan); "plan")]
    #[test_case(ModelJob::Fast => Some(ModelPurpose::Fast); "fast")]
    #[test_case(ModelJob::Best => Some(ModelPurpose::Best); "best")]
    #[test_case(ModelJob::Subagent => None; "subagent")]
    fn a_model_job_maps_to_its_routing_purpose(job: ModelJob) -> Option<ModelPurpose> {
        model_purpose(job)
    }
}
