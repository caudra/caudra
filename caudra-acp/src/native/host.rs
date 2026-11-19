//! The host's side of the control RPC: it resolves each request's intent from its own config,
//! stamps the attachment's controller on it, runs it as a session command, and keeps how each
//! operation ended so a client whose link dropped can ask.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use caudra_agent::agent::aside::AsideQuestion;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::context::ContextKey;
use caudra_agent::native::{
    TaskArchive, WirePeerAnswer, WirePeerCommand, WirePeerRead, WireSelectedMode, WireShellOutput,
    WireTaskPage, WireValueRef, wire_transcript,
};
use caudra_agent::peers::{NO_PEER, PeerAnswer, PeerSession};
use caudra_agent::permissions::PermissionAnswer;
use caudra_agent::session::control::{
    AgentCommand, AsideAsk, AsidePrompt, AsideRequest, AutopilotReceipt, AutopilotRequest,
    CancelTarget, ClientImplement, ClientSpend, ControlError, ControlReply, Controller,
    ControllerHold, ForkedSession, GoalRequest, HoldChange, HostImplemented, LiveCommand,
    ModeModel, ModeSelected, PlanImplementation, QueueAdmission, QueuePrompt, QueueRequest,
    QueuedMessage, Restored, SessionCommand, SessionControl, SessionModel, SessionRequest,
    SessionSettings, TASK_UNAVAILABLE, TaskGuideReceipt, TaskGuideState, Transition,
    TransitionReceipt, UnsupportedControl,
};
use caudra_agent::session::query::{SessionQuery, ToolsPreviewSelection};
use caudra_agent::session::transition::TransitionHold;
use caudra_agent::task_guidance::{GuidanceRefusal, TaskGuidance};
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::types::Answerer;
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentInput, AgentMode, InputDraft, McpCommand, PromptAdmission, QueueChangeRefusal,
    QueueDelivery, SettingsChange,
};
use caudra_automation::request::{AutomationRequest, SessionSignal};
use caudra_automation::snapshot::PauseSource;
use caudra_providers::provider::BoxFuture;
use caudra_providers::{AutopilotMessageKind, AutopilotOrigin, Message};
use caudra_storage::background::BackgroundCursor;
use caudra_storage::id::SessionId;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_workflow::WorkflowRequest;
use flume::{Receiver, Sender};
use smol::future;
use smol::lock::RwLock;

use super::backlog::{Backlog, LinkLimits};
use super::peer::PeerReviews;
use super::rpc::{
    OperationId, WireAgentCommand, WireAsideKind, WireAutomationSignal, WireAutopilotRequest,
    WireChunk, WireClientSpend, WireControlError, WireDraft, WireHold, WireImplementOpening,
    WireMcpCommand, WireOperation, WireOperationStatus, WireOutcome, WirePrompt, WireQuery,
    WireQueryAnswer, WireQueueRemoval, WireRead, WireReply, WireRequest, WireRestored, WireResult,
    WireTaskGuideState, WireTransition,
};
use crate::errors::OBSERVING;
use crate::locked;

/// How many settled operations the host remembers per controller for a status check.
const SETTLED_KEPT: usize = 256;
/// What the session's reopening found never changes, so a read of it carries no revision.
const REOPENED_REVISION: u64 = 0;
/// Why a controller's spend is refused: the session counts it toward its goal and autopilot.
pub const UNCOUNTABLE_SPEND: &str =
    "a controller's spend must cost a finite amount of zero or more";
/// What a continuation answers when its admission ended without saying how.
pub const CONTINUATION_ENDED: &str = "the continuation ended before it was admitted";
/// Why a controller may not stop the host's workflow runtime: only the host does.
pub const HOST_SHUTS_WORKFLOWS: &str = "Only the host shuts its workflow runtime down";
/// What runs code on the host, before what it names, each held to the link's policy.
pub const START_WORKFLOW: &str = "Starting workflow";
pub const RESUME_WORKFLOW: &str = "Resuming workflow run";
pub const TRUST_WORKFLOW: &str = "Trusting workflow";
pub const ARM_AUTOMATION: &str = "Arming automation";
pub const TRUST_AUTOMATION: &str = "Trusting automation";
/// Autopilot answers the session's prompts and continues its runs unasked.
pub const ENGAGE_AUTOPILOT: &str = "Engaging autopilot";
/// What an answer that files a permission rule on the host does, held to the link's policy as
/// what runs code is: the rule lets code run there unasked.
pub const SAVE_PERMISSION_RULE: &str = "Saving a permission rule";
/// What a request that hides the session from the host's other clients, or shows it again,
/// does, held to the link's policy as what runs code is: it changes who reaches the host's
/// session.
pub const CHANGE_PRIVACY: &str = "Changing who sees the session";
/// What a request that holds the session's own runs for a worktree removal does, held to the
/// link's policy as what runs code is: the removal deletes the session's files on the host.
pub const VACATE_WORKTREE: &str = "Removing the session's worktree";
/// What a request that holds the session's work still for a workspace change does, held to the
/// link's policy as what runs code is: the change moves where the session's code runs.
pub const HOLD_TRANSITION: &str = "Holding the session's work for a workspace change";
/// What a prompt or mode that names a plan file on the host does, held to the link's policy as
/// what runs code is: the session reads that file, and writes it while it plans.
pub const PLAN_IN_FILE: &str = "Planning in a file on the host";
/// What a prompt that names an MCP prompt does, held to the link's policy as what runs code is:
/// the host's own MCP servers expand it.
pub const RUN_MCP_PROMPT: &str = "Running an MCP prompt on the host";
/// What starts an MCP server's process on the host: turning it on, or connecting it again.
pub const START_MCP_SERVER: &str = "Starting MCP server";
pub const TRUST_MCP_SERVER: &str = "Trusting MCP server";
/// What a buffer click does: it runs the code of the host's plugin that holds the buffer.
pub const CLICK_BUFFER: &str = "Clicking a tool's buffer";
/// What lets peers start the session's turns with no person reviewing their messages, held to
/// the link's policy as a saved permission rule is: their messages run as prompts unasked.
pub const ADMIT_PEERS_UNREVIEWED: &str = "Letting peers prompt the session unreviewed";

/// What the host resolves a request's intent into, from its own config and workspace.
pub type Resolving<T> = BoxFuture<'static, Result<T, String>>;

/// The host's resolution of what a remote controller asks by intent.
pub trait HostIntents: Send + Sync {
    /// A prompt, its mentions and commits checked against the host's workspace.
    fn prompt(&self, prompt: WirePrompt) -> Resolving<AgentInput>;
    fn selection(&self, spec: String, thinking: String, fast: bool) -> Resolving<SessionModel>;
    /// The settings the host's config holds now.
    fn settings(&self) -> Resolving<SessionSettings>;
    fn transition(&self, transition: WireTransition) -> Resolving<Transition>;
    fn settings_change(
        &self,
        model: Option<String>,
        thinking: Option<String>,
    ) -> Resolving<SettingsChange>;
    /// Refuses `action`, which runs code on the host, unless the link may run shell commands.
    fn admit_code(&self, action: &str) -> Result<(), String>;
    /// The plan `plan` names, as the host resolves the session's own.
    fn plan(&self, plan: PlanTarget) -> Result<PlanTarget, String>;
    /// Runs the next prompts the link's controllers send in `mode`, the one the session's
    /// runtime selected for one of them.
    fn follow_mode(&self, mode: AgentMode);
    /// Runs the fork on the host, answering the session it became.
    fn adopt_fork(&self, fork: ForkedSession) -> Resolving<SessionId>;
    /// Starts `plan`'s implementation on `input` in a fresh session the host runs, answering
    /// the session it started.
    fn implement(&self, input: AgentInput, plan: PlanImplementation) -> Resolving<HostImplemented>;
    /// Runs `action` of the live buffer `buffer` names at `row`, held to the link's policy as
    /// what runs code is. `None` when the link was never sent the buffer it named. False when
    /// the host knows no such buffer or action.
    fn buffer_action(&self, buffer: Option<u64>, action: &str, row: usize) -> Resolving<bool>;
    /// Hides the session from the host's other clients while `private`, else shows it again,
    /// once its lease records it.
    fn set_private(&self, private: bool) -> Resolving<()>;
    /// The sessions the host holds private, which a link never reads of the host's sessions.
    fn private_sessions(&self) -> Resolving<HashSet<SessionId>>;
}

/// What a link answers a [`WireRead`] from: what it holds for the attachment, never the
/// session. It reads the session's task archive and commands' output too, and holds what is too
/// large to answer inline.
pub trait ChunkSource: Send + Sync {
    fn read(&self, read: &WireRead) -> Option<WireChunk>;
    /// The session's task runtime as it stands.
    fn tasks(&self) -> Option<BackgroundTasks>;
    /// The session's workflow runtime as it stands.
    fn workflow(&self) -> Option<WorkflowHandle>;
    /// Holds `json` for the link to read a chunk at a time.
    fn hold(&self, json: String) -> WireValueRef;
    /// The transcript an interrupted task saved before the session's reopening.
    fn interrupted_transcript(&self, task_id: &str) -> Option<Arc<Vec<Message>>>;
    /// The session's peer registration as it stands.
    fn peer(&self) -> Option<PeerSession>;
    /// Whether the link was sent the live buffer `buffer_id`, which the session still holds.
    fn sent_buffer(&self, buffer_id: u64) -> bool;
}

/// What a query reads: what the session's runtime answers, or what the link reads of the
/// session's task runtime, as a tab of the host reads it of its own.
enum HostQuery {
    Session(SessionQuery),
    Tasks(TaskRead),
    Interrupted(String),
}

enum TaskRead {
    History(Option<BackgroundCursor>),
    Status(String),
    Transcript(String),
    ShellOutput(String),
}

impl TaskRead {
    async fn answer(
        self,
        tasks: &BackgroundTasks,
        hold: impl FnOnce(String) -> WireValueRef,
    ) -> Result<WireQueryAnswer, String> {
        let archive = TaskArchive(tasks);
        let fitted = |error: serde_json::Error| error.to_string();
        Ok(match self {
            Self::History(before) => {
                let mut page = WireTaskPage::of(archive.page(before).await?);
                page.fit(hold).map_err(fitted)?;
                WireQueryAnswer::TaskHistory { page }
            }
            Self::Status(id) => WireQueryAnswer::TaskStatus {
                card: Box::new(archive.status(&id).await?),
            },
            Self::Transcript(invocation) => {
                let mut transcript = wire_transcript(archive.transcript(&invocation).await?);
                if let Some(transcript) = &mut transcript {
                    transcript.fit(hold).map_err(fitted)?;
                }
                WireQueryAnswer::TaskTranscript { transcript }
            }
            Self::ShellOutput(execution_id) => {
                let mut output = WireShellOutput::of(&archive.shell_output(&execution_id).await?);
                output.fit(hold).map_err(fitted)?;
                WireQueryAnswer::ShellOutput { output }
            }
        })
    }
}

type Pending = BoxFuture<'static, WireResult>;

/// What one controller's operations came to, across every link it opens to the host.
#[derive(Default)]
pub struct OperationRegistry(Mutex<Operations>);

#[derive(Default)]
struct Operations {
    last: Option<OperationId>,
    running: HashMap<OperationId, Vec<Sender<WireResult>>>,
    settled: HashMap<OperationId, WireResult>,
    order: VecDeque<OperationId>,
}

enum Standing {
    Settled(WireResult),
    Running(Receiver<WireResult>),
    Unknown,
}

impl OperationRegistry {
    /// Takes `op` unless the controller used it, or a later id, already.
    fn take(&self, op: OperationId) -> bool {
        let mut operations = locked(&self.0);
        if operations.last.is_some_and(|last| op <= last) {
            return false;
        }
        operations.last = Some(op);
        true
    }

    fn begin(&self, op: OperationId) {
        locked(&self.0).running.insert(op, Vec::new());
    }

    fn settle(&self, op: OperationId, result: &WireResult) {
        let mut operations = locked(&self.0);
        for watcher in operations.running.remove(&op).into_iter().flatten() {
            let _ = watcher.send(result.clone());
        }
        operations.settled.insert(op, result.clone());
        operations.order.push_back(op);
        while operations.order.len() > SETTLED_KEPT {
            if let Some(forgotten) = operations.order.pop_front() {
                operations.settled.remove(&forgotten);
            }
        }
    }

    fn standing(&self, op: OperationId) -> Standing {
        let mut operations = locked(&self.0);
        if let Some(result) = operations.settled.get(&op) {
            return Standing::Settled(result.clone());
        }
        match operations.running.get_mut(&op) {
            Some(watchers) => {
                let (watcher, settled) = flume::bounded(1);
                watchers.push(watcher);
                Standing::Running(settled)
            }
            None => Standing::Unknown,
        }
    }

    /// How `op` ended, once it has.
    async fn status(&self, op: OperationId) -> WireOperationStatus {
        let result = match self.standing(op) {
            Standing::Settled(result) => result,
            Standing::Running(settled) => match settled.recv_async().await {
                Ok(result) => result,
                Err(_) => return WireOperationStatus::Unknown,
            },
            Standing::Unknown => return WireOperationStatus::Unknown,
        };
        WireOperationStatus::Settled {
            result: Box::new(result),
        }
    }
}

/// One attachment's control of a session: what its controller asks, run as session commands.
pub struct HostRpc {
    control: Arc<dyn SessionControl>,
    controller: Controller,
    /// Which of the controller's attachments this is, which fences what it holds.
    generation: u64,
    intents: Arc<dyn HostIntents>,
    operations: Arc<OperationRegistry>,
    chunks: Arc<dyn ChunkSource>,
    /// Whether the attachment holds the session's own runs for a removal, which it lets go
    /// of when the link drops.
    holds_for_removal: AtomicBool,
    /// What the attachment holds still for a workspace transition its tab runs, which it lets
    /// go of when the link drops.
    transition: Arc<Mutex<TransitionHolds>>,
    /// Read by each pick the link asked until the session answered it, so a prompt the link
    /// asks after a pick resolves in what it picked.
    picks: Arc<RwLock<()>>,
    /// The steering queue each of the session's running tasks reads, which the link's task
    /// queue operations change.
    task_guidance: Option<TaskGuidance>,
    /// The review tokens of the session's peer the link's client names by id.
    reviews: Arc<PeerReviews>,
    backlog: Arc<Backlog>,
    /// Whether the attachment only observes the session: it is refused every operation but a
    /// read, and holds nothing of the session.
    read_only: bool,
}

/// What a link holds still of the session for a workspace transition its tab runs. A hold
/// landing after a release asked since it was asked lets go at once.
#[derive(Default)]
struct TransitionHolds {
    releases: u64,
    held: Option<TransitionHold>,
}

impl HostRpc {
    pub fn new(
        control: Arc<dyn SessionControl>,
        controller: Controller,
        generation: u64,
        intents: Arc<dyn HostIntents>,
        operations: Arc<OperationRegistry>,
        chunks: Arc<dyn ChunkSource>,
        task_guidance: Option<TaskGuidance>,
    ) -> Self {
        Self {
            control,
            controller,
            generation,
            intents,
            operations,
            chunks,
            holds_for_removal: AtomicBool::new(false),
            transition: Arc::default(),
            picks: Arc::default(),
            task_guidance,
            reviews: Arc::default(),
            backlog: Arc::new(Backlog::new(LinkLimits::default())),
            read_only: false,
        }
    }

    /// This attachment, refused every operation but a read when `read_only`.
    pub fn read_only(self, read_only: bool) -> Self {
        Self { read_only, ..self }
    }

    #[cfg(test)]
    fn limited(self, limits: LinkLimits) -> Self {
        Self {
            backlog: Arc::new(Backlog::new(limits)),
            ..self
        }
    }

    /// Runs `requests` in the order they came while `admitted` lets the link reach the session,
    /// answering each on `replies` once it settled. Takes no further request while the link
    /// runs as many operations, or holds as many reply bytes unwritten, as its limits allow.
    /// Ends when the link drops, letting go of every hold the attachment has on the session.
    /// An operation it already began runs on, and its outcome stays for a status check.
    pub async fn serve(
        &self,
        requests: Receiver<WireRequest>,
        replies: Sender<WireReply>,
        admitted: impl Fn() -> Result<(), String>,
    ) {
        self.serve_requests(requests, replies, admitted).await;
        if self.read_only {
            return;
        }
        self.release_transition();
        let released =
            self.request(|reply| SessionCommand::Queue(self.hold(HoldChange::Release, reply)));
        if let Err(error) = released.await {
            tracing::warn!(
                ?error,
                controller = %self.controller.id,
                generation = self.generation,
                "the session kept the holds of a dropped attachment"
            );
        }
        if self.holds_for_removal.load(Ordering::Acquire) {
            let lifted = self.request(|reply| SessionCommand::HoldForRemoval {
                worktree: None,
                reply,
            });
            if let Err(error) = lifted.await {
                tracing::warn!(
                    ?error,
                    controller = %self.controller.id,
                    generation = self.generation,
                    "the session kept holding its runs for a dropped attachment's removal"
                );
            }
        }
    }

    fn hold(&self, change: HoldChange, reply: ControlReply<bool>) -> QueueRequest {
        QueueRequest::ControllerHold {
            controller: self.controller.id,
            generation: self.generation,
            change,
            reply,
        }
    }

    /// Lets go of `bytes` of replies the link wrote.
    pub fn written(&self, bytes: usize) {
        self.backlog.written(bytes);
    }

    async fn serve_requests(
        &self,
        requests: Receiver<WireRequest>,
        replies: Sender<WireReply>,
        admitted: impl Fn() -> Result<(), String>,
    ) {
        loop {
            let running = self.backlog.admit().await;
            let Ok(WireRequest { op, operation }) = requests.recv_async().await else {
                return;
            };
            if let Err(message) = admitted() {
                let _ = replies.send(running.answer(WireReply {
                    op,
                    result: Err(WireControlError::Refused { message }),
                }));
                continue;
            }
            if self.read_only && !operation.reads() {
                let _ = replies.send(running.answer(WireReply {
                    op,
                    result: Err(WireControlError::Refused {
                        message: OBSERVING.to_owned(),
                    }),
                }));
                continue;
            }
            if !self.operations.take(op) {
                tracing::warn!(
                    op = op.0,
                    controller = %self.controller.id,
                    "native request reused an operation id"
                );
                let _ = replies.send(running.answer(WireReply {
                    op,
                    result: Err(WireControlError::Duplicate { op }),
                }));
                continue;
            }
            let operations = Arc::clone(&self.operations);
            let replies = replies.clone();
            let recorded = !matches!(
                operation,
                WireOperation::Status { .. }
                    | WireOperation::Read { .. }
                    | WireOperation::PeerRead { .. }
            );
            if recorded {
                operations.begin(op);
            }
            let pending = match self.issue(operation).await {
                Ok(pending) => pending,
                Err(error) => Box::pin(future::ready(Err(error))),
            };
            smol::spawn(async move {
                let result = pending.await;
                if recorded {
                    operations.settle(op, &result);
                }
                let _ = replies.send(running.answer(WireReply { op, result }));
            })
            .detach();
        }
    }

    /// Hands `command` to the session now, the answer coming later.
    fn request<T: Send + 'static>(
        &self,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    ) -> BoxFuture<'static, Result<T, WireControlError>> {
        let answer = self.answer(|reply| command(reply).into());
        Box::pin(async move { Ok(answer.await?) })
    }

    /// What the session answers `request`, as its own front end asks it.
    fn answer<T: Send + 'static>(
        &self,
        request: impl FnOnce(ControlReply<T>) -> SessionRequest,
    ) -> BoxFuture<'static, Result<T, ControlError>> {
        let (reply, answer) = ControlReply::channel();
        let sent = self.control.request(request(reply));
        Box::pin(async move {
            sent?;
            answer
                .recv_async()
                .await
                .map_err(|_| ControlError::Closed)?
        })
    }

    fn ask<T: Send + 'static>(
        &self,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
        outcome: impl FnOnce(T) -> WireOutcome + Send + 'static,
    ) -> Pending {
        let answer = self.request(command);
        Box::pin(async move { answer.await.map(outcome) })
    }

    /// [`Self::ask`] for a pick, which the session then puts in force once nothing runs, as
    /// it would for a tab running it in process: the tab's copy cannot ask the session's loop.
    async fn pick<T: Send + 'static>(
        &self,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
        outcome: impl FnOnce(T) -> WireOutcome + Send + 'static,
    ) -> Pending {
        let picking = self.picks.read_arc().await;
        let picked = self.request(command);
        let control = Arc::clone(&self.control);
        Box::pin(async move {
            let picked = picked.await?;
            let (reply, _) = ControlReply::channel();
            if let Err(error) = control.request(SessionCommand::AdoptSelection { reply }.into()) {
                tracing::warn!(%error, "the session took no adoption of a link's pick");
            }
            let outcome = outcome(picked);
            drop(picking);
            Ok(outcome)
        })
    }

    fn queue<T: Send + 'static>(
        &self,
        request: impl FnOnce(ControlReply<T>) -> QueueRequest,
        outcome: impl FnOnce(T) -> WireOutcome + Send + 'static,
    ) -> Pending {
        self.ask(|reply| SessionCommand::Queue(request(reply)), outcome)
    }

    /// Answers at once with what `change` made of the guidance waiting for one of the
    /// session's tasks, `None` once refused or while the session holds no task guidance.
    fn guidance<T>(
        &self,
        change: impl FnOnce(&TaskGuidance) -> Result<T, QueueChangeRefusal>,
        outcome: impl FnOnce(Option<T>) -> WireOutcome,
    ) -> Pending {
        let changed = self
            .task_guidance
            .as_ref()
            .ok_or(QueueChangeRefusal::Gone)
            .and_then(change)
            .inspect_err(|refusal| {
                tracing::debug!(%refusal, controller = %self.controller.id, "a link's change of task guidance was refused");
            })
            .ok();
        Box::pin(future::ready(Ok(outcome(changed))))
    }

    fn stamped(&self) -> Option<Controller> {
        Some(self.controller.clone())
    }

    /// Refuses `action`, when the request runs code on the host, as the link's policy says.
    fn admit_code(&self, action: Option<String>) -> Result<(), WireControlError> {
        action
            .map_or(Ok(()), |action| self.intents.admit_code(&action))
            .map_err(|message| WireControlError::Refused { message })
    }

    /// The plan a controller names, once the link may name a file on the host and the host
    /// resolves it.
    fn planned(&self, plan: Option<PlanTarget>) -> Result<Option<PlanTarget>, WireControlError> {
        plan.map(|plan| self.hosted(plan)).transpose()
    }

    fn hosted(&self, plan: PlanTarget) -> Result<PlanTarget, WireControlError> {
        if let PlanTarget::Local(_) = plan {
            self.admit_code(Some(PLAN_IN_FILE.to_owned()))?;
        }
        self.intents
            .plan(plan)
            .map_err(|message| WireControlError::Refused { message })
    }

    /// What `prompt` runs as on the host, resolved once the session answered every pick the
    /// link asked before it.
    async fn input(&self, mut prompt: WirePrompt) -> Result<AgentInput, WireControlError> {
        drop(self.picks.write().await);
        if prompt.prompt.is_some() {
            self.admit_code(Some(RUN_MCP_PROMPT.to_owned()))?;
        }
        prompt.plan = self.planned(prompt.plan.take())?;
        resolved(self.intents.prompt(prompt)).await
    }

    /// Resolves `operation`'s intent and hands it to the session.
    async fn issue(&self, operation: WireOperation) -> Result<Pending, WireControlError> {
        Ok(match operation {
            WireOperation::Status { of } => {
                let operations = Arc::clone(&self.operations);
                Box::pin(async move {
                    Ok(WireOutcome::Status {
                        status: operations.status(of).await,
                    })
                })
            }
            WireOperation::SetModel { spec } => {
                self.pick(
                    |reply| SessionCommand::SetModel { spec, reply },
                    |model| WireOutcome::Model {
                        model: model.into(),
                    },
                )
                .await
            }
            WireOperation::SetMode { mode, kept, plan } => {
                let plan = self.planned(plan)?;
                let intents = Arc::clone(&self.intents);
                self.pick(
                    |reply| SessionCommand::SetMode {
                        mode,
                        plan,
                        model: match kept {
                            true => ModeModel::Kept,
                            false => ModeModel::Remembered,
                        },
                        reply,
                    },
                    move |selected: ModeSelected| {
                        intents.follow_mode(selected.mode.clone());
                        WireOutcome::from(selected)
                    },
                )
                .await
            }
            WireOperation::SetThinking { thinking } => self.ask(
                |reply| SessionCommand::SetThinking { thinking, reply },
                |thinking| WireOutcome::Thinking {
                    thinking: thinking.to_string(),
                },
            ),
            WireOperation::SetFast { fast } => {
                self.ask(|reply| SessionCommand::SetFast { fast, reply }, done)
            }
            WireOperation::Rewind { message } => {
                self.ask(|reply| SessionCommand::Rewind { message, reply }, restored)
            }
            WireOperation::Revert { at, mode } => self.ask(
                |reply| SessionCommand::Revert {
                    at,
                    mode: mode.into(),
                    reply,
                },
                restored,
            ),
            WireOperation::Unrevert => {
                self.ask(|reply| SessionCommand::Unrevert { reply }, restored)
            }
            WireOperation::Fork { at } => {
                let forking = self.request(|reply| SessionCommand::Fork {
                    at,
                    into: None,
                    reply,
                });
                let intents = Arc::clone(&self.intents);
                Box::pin(async move {
                    let mut fork = forking.await?;
                    let (draft, warning) = (fork.draft.take(), fork.warning.take());
                    let session = resolved(intents.adopt_fork(fork)).await?;
                    Ok(WireOutcome::Forked {
                        session,
                        draft: draft.map(Into::into),
                        warning,
                    })
                })
            }
            WireOperation::ClearAndImplement {
                target,
                content,
                header,
            } => {
                let target = self.hosted(target)?;
                let mut input = self
                    .input(WirePrompt {
                        text: format!("{header}\n\n{content}"),
                        ..WirePrompt::default()
                    })
                    .await?;
                input.mode = AgentMode::Build;
                input.plan = Some(target.clone());
                let plan = PlanImplementation {
                    target,
                    content,
                    header,
                };
                let implementing = self.intents.implement(input, plan);
                Box::pin(async move {
                    let HostImplemented { session, warning } = resolved(implementing).await?;
                    Ok(WireOutcome::Implemented { session, warning })
                })
            }
            WireOperation::Transition { transition } => {
                let moves = matches!(transition, WireTransition::Rebind { .. });
                let transition = resolved(self.intents.transition(transition)).await?;
                let transition = match (transition, moves.then(|| self.take_transition())) {
                    (Transition::Rebind(target), Some(Some(held))) => {
                        Transition::HeldRebind { target, held }
                    }
                    (transition, _) => transition,
                };
                self.ask(
                    |reply| SessionCommand::Transition { transition, reply },
                    |TransitionReceipt {
                         boundary_run_id,
                         rewrite_generation,
                     }| WireOutcome::Transitioned {
                        boundary_run_id,
                        rewrite_generation,
                    },
                )
            }
            WireOperation::AsideStart {
                task_id,
                kind,
                header,
                prompt,
            } => {
                let input = self.input(prompt).await?;
                let ask = AsideAsk {
                    header,
                    question: AsideQuestion {
                        text: input.message,
                        images: input.images,
                        mentions: input.mentions,
                        commits: input.commits,
                    },
                };
                let prompt = match kind {
                    WireAsideKind::Question => AsidePrompt::Question(ask),
                    WireAsideKind::NewThread => AsidePrompt::NewThread(ask),
                    WireAsideKind::CatchUp => AsidePrompt::CatchUp(ask),
                    WireAsideKind::Clarify { context } => AsidePrompt::Clarify { ask, context },
                };
                let controller = self.stamped();
                self.ask(
                    |reply| {
                        SessionCommand::Aside(AsideRequest::Start {
                            task_id,
                            prompt,
                            controller,
                            reply,
                        })
                    },
                    |admission| WireOutcome::Aside {
                        admission: admission.into(),
                    },
                )
            }
            WireOperation::AsideStop { run_id } => self.ask(
                |reply| SessionCommand::Aside(AsideRequest::Stop { run_id, reply }),
                flag,
            ),
            WireOperation::AsideForget {
                task_id,
                clarifying,
            } => self.ask(
                |reply| {
                    SessionCommand::Aside(AsideRequest::Forget {
                        task_id,
                        clarifying,
                        reply,
                    })
                },
                flag,
            ),
            WireOperation::GoalSet { condition } => self.ask(
                |reply| SessionCommand::Goal(GoalRequest::Set { condition, reply }),
                |admission| WireOutcome::Goal {
                    admission: admission.into(),
                },
            ),
            WireOperation::GoalClear => self.ask(
                |reply| SessionCommand::Goal(GoalRequest::Clear { reply }),
                |condition| WireOutcome::GoalCleared { condition },
            ),
            WireOperation::GoalLimit { limit } => self.ask(
                |reply| SessionCommand::Goal(GoalRequest::SetContinuationLimit { limit, reply }),
                done,
            ),
            WireOperation::Autopilot { request } => {
                self.admit_code(autopilot_code(&request))?;
                self.ask(
                    |reply| SessionCommand::Autopilot {
                        request: request.into(),
                        reply,
                    },
                    |AutopilotReceipt { engaged, goal }| WireOutcome::Autopilot {
                        engaged,
                        goal: goal.map(Into::into),
                    },
                )
            }
            WireOperation::GuideTask {
                task_id,
                prompt,
                interrupt,
            } => {
                let message = self.queued(prompt).await?;
                let guiding = self.request(|reply| SessionCommand::GuideTask {
                    task_id,
                    message,
                    interrupt,
                    reply,
                });
                Box::pin(async move {
                    let TaskGuideReceipt { task_id, state } = guiding.await?;
                    let state = match state {
                        TaskGuideState::Managed(state) => WireTaskGuideState::Managed { state },
                        TaskGuideState::LiveSubagent => WireTaskGuideState::LiveSubagent,
                        TaskGuideState::Continuing { call_id, outcome } => {
                            WireTaskGuideState::Continuing {
                                call_id,
                                admitted: outcome
                                    .recv()
                                    .await
                                    .unwrap_or_else(|_| Err(CONTINUATION_ENDED.into()))
                                    .map(Box::new),
                            }
                        }
                    };
                    Ok(WireOutcome::TaskGuided { task_id, state })
                })
            }
            WireOperation::RunLearner => {
                self.ask(|reply| SessionCommand::RunLearner { reply }, flag)
            }
            WireOperation::RetryNow { task_id } => self.ask(
                |reply| SessionCommand::Conversation {
                    task_id,
                    command: LiveCommand::RetryNow,
                    reply,
                },
                done,
            ),
            WireOperation::SwitchConversation {
                task_id,
                model,
                thinking,
            } => self.ask(
                |reply| SessionCommand::SwitchConversation {
                    task_id,
                    model,
                    thinking,
                    reply,
                },
                done,
            ),
            WireOperation::SwitchTask {
                task_id,
                model,
                thinking,
            } => {
                let change = resolved(self.intents.settings_change(model, thinking)).await?;
                self.ask(
                    |reply| SessionCommand::SwitchTask {
                        task_id,
                        change: Box::new(change),
                        reply,
                    },
                    |switched| WireOutcome::TaskSwitched {
                        switched: switched.into(),
                    },
                )
            }
            WireOperation::Compact => self.ask(|reply| SessionCommand::Compact { reply }, done),
            WireOperation::Run { command } => self.ask(
                |reply| SessionCommand::Run {
                    command: command.into(),
                    reply,
                },
                done,
            ),
            WireOperation::CancelRun { run_id } => self.ask(
                |reply| SessionCommand::CancelRun {
                    target: run_id.map_or(CancelTarget::Current, CancelTarget::Run),
                    reply,
                },
                |outcome| WireOutcome::Cancel {
                    outcome: outcome.into(),
                },
            ),
            WireOperation::SetTitle { title } => {
                self.ask(|reply| SessionCommand::SetTitle { title, reply }, done)
            }
            WireOperation::Answer {
                request_id,
                payload,
            } => {
                let by = Answerer::Controller {
                    label: self.controller.label.clone(),
                };
                self.ask(
                    |reply| SessionCommand::Answer {
                        request_id,
                        payload,
                        by,
                        reply,
                    },
                    flag,
                )
            }
            WireOperation::PermissionAnswer { request_id, answer } => {
                let answer = PermissionAnswer::from(answer);
                if answer.writes_rule() {
                    self.admit_code(Some(SAVE_PERMISSION_RULE.to_owned()))?;
                }
                let by = Answerer::Controller {
                    label: self.controller.label.clone(),
                };
                self.ask(
                    |reply| SessionCommand::PermissionAnswer {
                        request_id,
                        answer,
                        by,
                        reply,
                    },
                    flag,
                )
            }
            WireOperation::ReloadSettings => {
                let settings = resolved(self.intents.settings()).await?;
                self.ask(
                    |reply| SessionCommand::ReloadSettings {
                        settings: Box::new(settings),
                        reply,
                    },
                    done,
                )
            }
            WireOperation::CommitSelection {
                spec,
                thinking,
                fast,
            } => {
                let selection = resolved(self.intents.selection(spec, thinking, fast)).await?;
                self.pick(
                    |reply| SessionCommand::CommitSelection {
                        selection: Box::new(selection),
                        reply,
                    },
                    done,
                )
                .await
            }
            WireOperation::Mcp { command } => {
                self.admit_code(mcp_code(&command))?;
                self.ask(
                    |reply| SessionCommand::Mcp {
                        command: command.into(),
                        reply,
                    },
                    done,
                )
            }
            WireOperation::AutomationSignal { signal } => self.ask(
                |reply| SessionCommand::AutomationSignal {
                    signal: signal.into(),
                    reply,
                },
                done,
            ),
            WireOperation::ClientSpend { spend } => self.spend(spend)?,
            WireOperation::BufferAction {
                buffer_id,
                action,
                row,
            } => {
                let buffer = self.chunks.sent_buffer(buffer_id).then_some(buffer_id);
                let value = resolved(self.intents.buffer_action(buffer, &action, row)).await?;
                Box::pin(future::ready(Ok(WireOutcome::Flag { value })))
            }
            WireOperation::ControllerHold { hold } => {
                self.queue(|reply| self.hold(HoldChange::Set(hold.into()), reply), flag)
            }
            WireOperation::QueueWithdraw => {
                let controller = self.controller.id;
                self.queue(
                    |reply| QueueRequest::WithdrawController { controller, reply },
                    WireOutcome::from,
                )
            }
            WireOperation::QueueSubmit {
                prompt,
                admission,
                plan_choice,
                displayed,
            } => {
                let input = Box::new(self.input(prompt).await?);
                let controller = self.stamped();
                self.queue(
                    |reply| QueueRequest::Submit {
                        prompt: if displayed {
                            QueuePrompt::Shown(input)
                        } else {
                            QueuePrompt::Prepared(input)
                        },
                        admission,
                        controller,
                        plan_choice,
                        reply,
                    },
                    queue_admission,
                )
            }
            WireOperation::QueueCompact { message_id } => {
                let controller = self.controller.clone();
                self.queue(
                    |reply| QueueRequest::Compact {
                        message_id,
                        controller,
                        reply,
                    },
                    queue_admission,
                )
            }
            WireOperation::QueueEdit {
                id,
                expected_revision,
                prompt,
            } => {
                let input = self.input(prompt).await?;
                self.queue(
                    |reply| QueueRequest::Edit {
                        id,
                        expected_revision,
                        input: Box::new(input),
                        reply,
                    },
                    flag,
                )
            }
            WireOperation::QueueBeginEdit {
                id,
                task_id: Some(task_id),
                ..
            } => self.guidance(
                |guidance| guidance.begin_edit(&task_id, id),
                |draft| WireOutcome::QueueDraft {
                    draft: draft.map(|draft| WireDraft {
                        text: draft.text,
                        images: Vec::new(),
                        paste_ranges: draft.paste_ranges,
                    }),
                },
            ),
            WireOperation::QueueBeginEdit {
                id,
                expected_revision,
                task_id: None,
            } => self.queue(
                |reply| QueueRequest::BeginEdit {
                    id,
                    expected_revision,
                    reply,
                },
                |draft| WireOutcome::QueueDraft {
                    draft: draft.map(Into::into),
                },
            ),
            WireOperation::QueueFinishEdit {
                id,
                prompt,
                task_id: Some(task_id),
                ..
            } => self.guidance(
                |guidance| {
                    guidance.finish_edit(
                        &task_id,
                        id,
                        InputDraft {
                            text: prompt.text,
                            paste_ranges: prompt.paste_ranges,
                        },
                    )
                },
                changed,
            ),
            WireOperation::QueueFinishEdit {
                id,
                expected_revision,
                prompt,
                task_id: None,
            } => {
                let message = self.queued(prompt).await?;
                self.queue(
                    |reply| QueueRequest::FinishEdit {
                        id,
                        expected_revision,
                        message,
                        reply,
                    },
                    flag,
                )
            }
            WireOperation::QueueCancelEdit {
                id,
                task_id: Some(task_id),
                ..
            } => self.guidance(|guidance| guidance.cancel_edit(&task_id, id), changed),
            WireOperation::QueueCancelEdit {
                id,
                expected_revision,
                task_id: None,
            } => self.queue(
                |reply| QueueRequest::CancelEdit {
                    id,
                    expected_revision,
                    reply,
                },
                flag,
            ),
            WireOperation::QueueMove {
                id,
                up,
                task_id: Some(task_id),
                ..
            } => self.guidance(
                |guidance| {
                    guidance
                        .move_item(&task_id, id, up, None)
                        .map_err(GuidanceRefusal::unfenced)
                },
                changed,
            ),
            WireOperation::QueueMove {
                id,
                expected_revision,
                up,
                task_id: None,
            } => self.queue(
                |reply| QueueRequest::Move {
                    id,
                    expected_revision,
                    up,
                    reply,
                },
                flag,
            ),
            WireOperation::QueueRemove {
                id,
                task_id: Some(task_id),
                ..
            } => self.guidance(
                |guidance| {
                    guidance
                        .remove(&task_id, id, None)
                        .map_err(GuidanceRefusal::unfenced)
                },
                |removed| WireOutcome::QueueRemoved {
                    removed: removed.map(|_| WireQueueRemoval {
                        id,
                        message_id: None,
                    }),
                },
            ),
            WireOperation::QueueRemove {
                id,
                expected_revision,
                task_id: None,
            } => self.queue(
                |reply| QueueRequest::Remove {
                    id,
                    expected_revision,
                    reply,
                },
                |removed| WireOutcome::QueueRemoved {
                    removed: removed.map(Into::into),
                },
            ),
            WireOperation::QueueSetAdmission {
                id,
                admission,
                task_id: Some(task_id),
                ..
            } => self.guidance(
                |guidance| match admission {
                    PromptAdmission::Interrupt => guidance
                        .promote(&task_id, id, None)
                        .map(drop)
                        .map_err(GuidanceRefusal::unfenced),
                    PromptAdmission::Queue | PromptAdmission::Steer => {
                        Err(QueueChangeRefusal::OtherLane)
                    }
                },
                changed,
            ),
            WireOperation::QueueSetAdmission {
                id,
                expected_revision,
                admission,
                task_id: None,
            } => self.queue(
                |reply| QueueRequest::SetAdmission {
                    id,
                    expected_revision,
                    admission,
                    reply,
                },
                flag,
            ),
            WireOperation::QueuePause { paused } => {
                self.queue(|reply| QueueRequest::Pause { paused, reply }, done)
            }
            WireOperation::QueueSetDelivery {
                together,
                expected_revision,
                task_id,
            } => {
                let delivery = if together {
                    QueueDelivery::TogetherNextTurn
                } else {
                    QueueDelivery::Separate
                };
                match task_id {
                    Some(task_id) => self.guidance(
                        |guidance| {
                            guidance
                                .set_delivery(&task_id, delivery, None)
                                .map_err(GuidanceRefusal::unfenced)
                        },
                        |set| set.map_or(WireOutcome::Flag { value: false }, done),
                    ),
                    None => self.queue(
                        |reply| QueueRequest::SetDelivery {
                            delivery,
                            expected_revision,
                            reply,
                        },
                        done,
                    ),
                }
            }
            WireOperation::QueueHold {
                id,
                expected_revision,
            } => self.queue(
                |reply| QueueRequest::Hold {
                    id,
                    expected_revision,
                    reply,
                },
                flag,
            ),
            WireOperation::QueueRelease {
                id,
                expected_revision,
            } => self.queue(
                |reply| QueueRequest::Release {
                    id,
                    expected_revision,
                    reply,
                },
                done,
            ),
            WireOperation::Query { query } => match self.host_query(query).await? {
                HostQuery::Session(query) => self.ask(
                    |reply| SessionCommand::Query { query, reply },
                    WireOutcome::from,
                ),
                HostQuery::Tasks(read) => self.read_tasks(read),
                HostQuery::Interrupted(task_id) => self.read_interrupted(&task_id),
            },
            WireOperation::Read { read } => Box::pin(future::ready(Ok(WireOutcome::Chunk {
                chunk: self.chunks.read(&read),
            }))),
            WireOperation::PeerRead { read } => self.read_peer(read),
            WireOperation::Peer { command } => self.peer(command)?,
            WireOperation::Task { target, operation } => {
                let controlling = self.answer(|reply| SessionRequest::Task {
                    target: target.into(),
                    operation: operation.into(),
                    reply,
                });
                Box::pin(async move {
                    Ok(WireOutcome::Task {
                        card: Box::new(controlling.await?),
                    })
                })
            }
            WireOperation::ShellStop { execution_id } => {
                let stopping = self.answer(|reply| SessionRequest::ShellStop {
                    execution_id,
                    reply,
                });
                Box::pin(async move {
                    stopping.await?;
                    Ok(WireOutcome::Done)
                })
            }
            WireOperation::ResumeInterrupted => {
                let resuming = self.answer(|reply| SessionRequest::ResumeInterrupted { reply });
                Box::pin(async move {
                    resuming.await?;
                    Ok(WireOutcome::Done)
                })
            }
            WireOperation::Workflow { request } => {
                if matches!(request, WorkflowRequest::Shutdown) {
                    return Err(WireControlError::Refused {
                        message: HOST_SHUTS_WORKFLOWS.into(),
                    });
                }
                self.admit_code(workflow_code(&request))?;
                let controlling = self.answer(|reply| SessionRequest::Workflow { request, reply });
                Box::pin(async move {
                    let result = match controlling.await {
                        Err(ControlError::Workflow(refused)) => Err(refused),
                        answered => Ok(answered?),
                    };
                    Ok(WireOutcome::Workflow { result })
                })
            }
            WireOperation::SetPrivate { private } => {
                self.admit_code(Some(CHANGE_PRIVACY.to_owned()))?;
                let setting = self.intents.set_private(private);
                Box::pin(async move { resolved(setting).await.map(done) })
            }
            WireOperation::Vacate { worktree } => {
                if worktree.is_some() {
                    self.admit_code(Some(VACATE_WORKTREE.to_owned()))?;
                }
                self.holds_for_removal
                    .store(worktree.is_some(), Ordering::Release);
                self.ask(
                    |reply| SessionCommand::HoldForRemoval { worktree, reply },
                    flag,
                )
            }
            WireOperation::HoldTransition {
                hold: false,
                workflow: _,
            } => {
                self.release_transition();
                Box::pin(future::ready(Ok(WireOutcome::Done)))
            }
            WireOperation::HoldTransition {
                hold: true,
                workflow,
            } => {
                self.admit_code(Some(HOLD_TRANSITION.to_owned()))?;
                self.hold_transition(workflow)
            }
            WireOperation::Automation { request } => {
                self.admit_code(automation_code(&request))?;
                let controlling =
                    self.answer(|reply| SessionRequest::Automation { request, reply });
                Box::pin(async move {
                    let result = match controlling.await {
                        Err(ControlError::Automation(refused)) => Err(refused),
                        answered => Ok(answered?),
                    };
                    Ok(WireOutcome::Automation { result })
                })
            }
        })
    }

    /// Holds the session's background tasks still, and its workflow runtime with `workflow`,
    /// answered once they are. A release asked meanwhile lets the hold go as it lands.
    fn hold_transition(&self, workflow: bool) -> Pending {
        let releases = locked(&self.transition).releases;
        let background = self.chunks.tasks();
        let workflow = workflow.then(|| self.chunks.workflow()).flatten();
        let holds = Arc::clone(&self.transition);
        Box::pin(async move {
            let hold = TransitionHold::hold(background.as_ref(), workflow.as_ref())
                .await
                .map_err(|message| WireControlError::Failed { message })?;
            let mut holds = locked(&holds);
            if holds.releases == releases {
                holds.held = Some(hold);
            }
            Ok(WireOutcome::Done)
        })
    }

    /// Lets go of what the link holds for a workspace transition, and of a hold still landing.
    fn release_transition(&self) {
        drop(self.take_transition());
    }

    /// Takes what the link holds for a workspace transition, letting go of a hold still
    /// landing.
    fn take_transition(&self) -> Option<TransitionHold> {
        let mut holds = locked(&self.transition);
        holds.releases += 1;
        holds.held.take()
    }

    /// What the session's peer registration answers `read`, read on the link as the host's own
    /// tab reads it, less the sessions the host holds private.
    fn read_peer(&self, read: WirePeerRead) -> Pending {
        let peer = self.chunks.peer();
        let reviews = Arc::clone(&self.reviews);
        let intents = Arc::clone(&self.intents);
        Box::pin(async move {
            let result = match peer {
                Some(peer) => read
                    .answer(
                        &peer,
                        |token| reviews.keep(token),
                        || intents.private_sessions(),
                    )
                    .await
                    .map(Box::new),
                None => Err(NO_PEER.to_owned()),
            };
            Ok(WireOutcome::Peer { result })
        })
    }

    /// Runs `command` on the session's peer registration, a review's token the one the link
    /// keeps under the id it names. Letting peers prompt the session unreviewed is held to the
    /// link's policy.
    fn peer(&self, command: WirePeerCommand) -> Result<Pending, WireControlError> {
        let command = match command.command(|id| self.reviews.kept(id)) {
            Ok(command) => command,
            Err(stale) => return Ok(Box::pin(future::ready(Ok(peer_answer(Err(stale)))))),
        };
        if command.admits_unreviewed() {
            self.admit_code(Some(ADMIT_PEERS_UNREVIEWED.to_owned()))?;
        }
        Ok(self.ask(|reply| SessionCommand::Peer { command, reply }, peer_answer))
    }

    /// The interrupted task's transcript, read from what the session's reopening found.
    fn read_interrupted(&self, task_id: &str) -> Pending {
        let mut transcript = wire_transcript(
            self.chunks
                .interrupted_transcript(task_id)
                .map(|messages| messages.to_vec()),
        );
        let fitted = transcript
            .as_mut()
            .map(|transcript| transcript.fit(|json| self.chunks.hold(json)))
            .transpose()
            .map_err(|error| WireControlError::Failed {
                message: error.to_string(),
            });
        Box::pin(future::ready(fitted.map(|_| WireOutcome::Query {
            revision: REOPENED_REVISION,
            answer: Box::new(WireQueryAnswer::TaskTranscript { transcript }),
        })))
    }

    /// What `query` reads of the task runtime, read on the link and answered with the revision of
    /// the tasks it read.
    fn read_tasks(&self, read: TaskRead) -> Pending {
        let chunks = Arc::clone(&self.chunks);
        Box::pin(async move {
            let failed = |message| WireControlError::Failed { message };
            let tasks = chunks
                .tasks()
                .ok_or_else(|| failed(TASK_UNAVAILABLE.to_owned()))?;
            let revision = tasks.snapshot().revision();
            let answer = read
                .answer(&tasks, |json| chunks.hold(json))
                .await
                .map_err(failed)?;
            Ok(WireOutcome::Query {
                revision,
                answer: Box::new(answer),
            })
        })
    }

    /// Resolves what `query` reads under: a preview's models and thinking from the host's config.
    async fn host_query(&self, query: WireQuery) -> Result<HostQuery, WireControlError> {
        Ok(HostQuery::Session(match query {
            WireQuery::ToolsPreview {
                profile,
                model,
                chat_model,
                thinking,
                mode,
                session_plan,
                cwd,
            } => {
                let chat_model =
                    resolved(self.intents.selection(chat_model, thinking.clone(), false))
                        .await?
                        .model;
                let SessionModel {
                    model, thinking, ..
                } = resolved(self.intents.selection(model, thinking, false)).await?;
                SessionQuery::ToolsPreview(Box::new(ToolsPreviewSelection {
                    profile,
                    model,
                    chat_model,
                    thinking,
                    mode: agent_mode(mode),
                    session_plan,
                    cwd,
                }))
            }
            WireQuery::Context { task_id } => {
                SessionQuery::Context(task_id.map_or(ContextKey::Main, ContextKey::task))
            }
            WireQuery::SubagentHistory => SessionQuery::SubagentHistory,
            WireQuery::RequestPrefix { task_id } => {
                SessionQuery::RequestPrefix(task_id.map(Arc::from))
            }
            WireQuery::PendingRequest { request_id } => SessionQuery::PendingRequest(request_id),
            WireQuery::TaskHistory { before } => {
                return Ok(HostQuery::Tasks(TaskRead::History(before)));
            }
            WireQuery::TaskStatus { id } => return Ok(HostQuery::Tasks(TaskRead::Status(id))),
            WireQuery::TaskTranscript { invocation } => {
                return Ok(HostQuery::Tasks(TaskRead::Transcript(invocation)));
            }
            WireQuery::ShellOutput { execution_id } => {
                return Ok(HostQuery::Tasks(TaskRead::ShellOutput(execution_id)));
            }
            WireQuery::InterruptedTranscript { task_id } => {
                return Ok(HostQuery::Interrupted(task_id));
            }
        }))
    }

    /// `prompt` as guidance or a queued draft, resolved as a prompt is.
    async fn queued(&self, prompt: WirePrompt) -> Result<QueuedMessage, WireControlError> {
        let input = self.input(prompt).await?;
        Ok(QueuedMessage {
            text: input.message,
            images: input.images,
            mentions: input.mentions,
            commits: input.commits,
            paste_ranges: input.paste_ranges,
        })
    }

    /// Takes a controller's side spend, which the session counts as its own, once it is a cost
    /// the session can count.
    fn spend(&self, spend: WireClientSpend) -> Result<Pending, WireControlError> {
        let WireClientSpend {
            provider,
            account,
            model,
            usage,
            cost,
            billing,
        } = spend;
        if cost.is_some_and(|cost| !cost.is_finite() || cost < 0.0) {
            return Err(WireControlError::Refused {
                message: UNCOUNTABLE_SPEND.into(),
            });
        }
        if !self
            .control
            .capabilities()
            .supports(&UnsupportedControl::ClientSpend)
        {
            return Err(ControlError::Unsupported(UnsupportedControl::ClientSpend).into());
        }
        self.control
            .request(
                SessionCommand::ClientSpend(Box::new(ClientSpend {
                    provider,
                    account,
                    model,
                    purpose: LedgerPurpose::Extract,
                    usage,
                    cost,
                    billing,
                }))
                .into(),
            )
            .map_err(WireControlError::from)?;
        Ok(Box::pin(future::ready(Ok(WireOutcome::Done))))
    }
}

/// What `request` is called when it runs code on the host: a start, a resume or a trust.
fn workflow_code(request: &WorkflowRequest) -> Option<String> {
    match request {
        WorkflowRequest::Start(launch) => Some(format!("{START_WORKFLOW} {}", launch.name)),
        WorkflowRequest::Resume { run_id, .. } => Some(format!("{RESUME_WORKFLOW} {run_id}")),
        WorkflowRequest::Trust { name, .. } => Some(format!("{TRUST_WORKFLOW} {name}")),
        _ => None,
    }
}

/// What `request` is called when it runs code on the host: an arming, new args arming again,
/// or a trust.
fn automation_code(request: &AutomationRequest) -> Option<String> {
    match request {
        AutomationRequest::Arm { name, .. } | AutomationRequest::SetArgs { name, .. } => {
            Some(format!("{ARM_AUTOMATION} {name}"))
        }
        AutomationRequest::Trust { name, .. } => Some(format!("{TRUST_AUTOMATION} {name}")),
        _ => None,
    }
}

/// What `command` is called when it runs code on the host: a server it starts, or one it
/// trusts to start.
fn mcp_code(command: &WireMcpCommand) -> Option<String> {
    match command {
        WireMcpCommand::Toggle {
            server,
            enabled: true,
        }
        | WireMcpCommand::Reconnect { server } => Some(format!("{START_MCP_SERVER} {server}")),
        WireMcpCommand::TrustOnce { server } | WireMcpCommand::TrustProject { server } => {
            Some(format!("{TRUST_MCP_SERVER} {server}"))
        }
        WireMcpCommand::Toggle { enabled: false, .. } | WireMcpCommand::Reject { .. } => None,
    }
}

/// What `request` is called when it engages autopilot, which runs code on the host as the
/// session's own front end would let it.
fn autopilot_code(request: &WireAutopilotRequest) -> Option<String> {
    match request {
        WireAutopilotRequest::Engage { .. } | WireAutopilotRequest::EngageOwningGoal => {
            Some(ENGAGE_AUTOPILOT.to_owned())
        }
        WireAutopilotRequest::Stop { .. } | WireAutopilotRequest::Settle { .. } => None,
    }
}

fn agent_mode(mode: WireSelectedMode) -> AgentMode {
    match mode {
        WireSelectedMode::Build => AgentMode::Build,
        WireSelectedMode::ReadOnly => AgentMode::ReadOnly,
        WireSelectedMode::Plan { path } => AgentMode::Plan(path),
        WireSelectedMode::RemotePlan { plan } => AgentMode::RemotePlan(plan),
    }
}

async fn resolved<T>(resolving: Resolving<T>) -> Result<T, WireControlError> {
    resolving
        .await
        .map_err(|message| WireControlError::Refused { message })
}

fn done((): ()) -> WireOutcome {
    WireOutcome::Done
}

fn flag(value: bool) -> WireOutcome {
    WireOutcome::Flag { value }
}

fn changed(changed: Option<()>) -> WireOutcome {
    flag(changed.is_some())
}

fn peer_answer(answer: Result<PeerAnswer, String>) -> WireOutcome {
    WireOutcome::Peer {
        result: answer.map(|answer| Box::new(WirePeerAnswer::from(answer))),
    }
}

fn restored(Restored { outcome, report }: Restored) -> WireOutcome {
    WireOutcome::Restored(Box::new(WireRestored {
        outcome: outcome.into(),
        report: report.map(Into::into),
    }))
}

fn queue_admission(admission: QueueAdmission) -> WireOutcome {
    WireOutcome::QueueAdmission {
        outcome: admission.outcome.into(),
        sequence: admission.sequence,
    }
}

impl From<WireAutopilotRequest> for AutopilotRequest {
    fn from(request: WireAutopilotRequest) -> Self {
        match request {
            WireAutopilotRequest::Engage { goal } => Self::Engage { goal },
            WireAutopilotRequest::EngageOwningGoal => Self::EngageOwningGoal,
            WireAutopilotRequest::Stop { by } => Self::Stop { by },
            WireAutopilotRequest::Settle { seq, outcome } => Self::Settle { seq, outcome },
        }
    }
}

impl From<WireHold> for ControllerHold {
    fn from(hold: WireHold) -> Self {
        match hold {
            WireHold::NextTurn { ready } => Self::NextTurn(ready),
            WireHold::AutomaticRuns { ready, heard } => Self::AutomaticRuns { ready, heard },
            WireHold::AutomationDelivery { ready } => Self::AutomationDelivery(ready),
            WireHold::Peer { blocked, paused } => Self::Peer { blocked, paused },
            WireHold::Submissions { prompt, goal } => Self::Submissions { prompt, goal },
            WireHold::Dispatch { allowed } => Self::Dispatch(allowed),
            WireHold::DecidesImplement { decides } => Self::DecidesImplement(decides),
            WireHold::Implement { chosen_by, opening } => {
                Self::Implement(Box::new(ClientImplement {
                    chosen_by,
                    opening: opening.map(|WireImplementOpening { seq, text }| {
                        Message::autopilot_observation(
                            text,
                            AutopilotOrigin {
                                seq,
                                kind: AutopilotMessageKind::Implement,
                            },
                        )
                    }),
                }))
            }
        }
    }
}

impl From<WireAgentCommand> for AgentCommand {
    fn from(command: WireAgentCommand) -> Self {
        match command {
            WireAgentCommand::Cancel { run_id } => Self::Cancel { run_id },
            WireAgentCommand::CancelAll => Self::CancelAll,
            WireAgentCommand::CancelSubagent { tool_use_id } => {
                Self::CancelSubagent { tool_use_id }
            }
            WireAgentCommand::RetryNow => Self::RetryNow,
            WireAgentCommand::CacheWarming { mode } => Self::CacheWarming(mode),
            WireAgentCommand::PrefixChanged => Self::PrefixChanged,
        }
    }
}

impl From<WireMcpCommand> for McpCommand {
    fn from(command: WireMcpCommand) -> Self {
        match command {
            WireMcpCommand::Toggle { server, enabled } => Self::Toggle { server, enabled },
            WireMcpCommand::Reconnect { server } => Self::Reconnect { server },
            WireMcpCommand::TrustOnce { server } => Self::TrustOnce { server },
            WireMcpCommand::TrustProject { server } => Self::TrustProject { server },
            WireMcpCommand::Reject { server } => Self::Reject { server },
        }
    }
}

impl From<WireAutomationSignal> for SessionSignal {
    fn from(signal: WireAutomationSignal) -> Self {
        match signal {
            WireAutomationSignal::HumanInput => Self::HumanInput,
            WireAutomationSignal::Pause => Self::Pause {
                by: PauseSource::User,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use caudra_agent::TaskCard;
    use caudra_agent::context::{
        ContextInventory, ContextModel, ContextReadiness, ContextReserve, ContextSnapshot,
        ContextUsage, ContextWindow, RequestPrefix,
    };
    use caudra_agent::restart::NOTHING_AWAITS_RESUME;
    use caudra_agent::session::changes::RestoreReport;
    use caudra_agent::session::control::{
        AsideAdmission, AutopilotReceipt, CancelOutcome, ControlCapabilities, ControlError,
        GoalAdmission, ModeSelected, QueueAdmission, QueueOutcome, QueueRefusal, QueueRequestKind,
        QueueWithdrawal, RestoreOutcome, Restored, SessionCommandKind, SessionController,
        SessionRequest, TaskGuideReceipt, TaskGuideState, TaskSwitched, Transition,
        TransitionReceipt,
    };
    use caudra_agent::session::query::{BoundPrefix, QueryAnswer, Revisioned};
    use caudra_automation::request::{AutomationError, AutomationResponse};
    use caudra_automation::snapshot::ArmOrigin;
    use caudra_workflow::{LaunchRequest, WorkflowError, WorkflowResponse};

    use caudra_agent::StoredSession;
    use caudra_agent::tools::ToolAudience;
    use caudra_agent::{
        AgentConfig, AgentInput, McpPromptRef, PromptAdmission, QueueItemId, SubagentHistoryStore,
    };
    use caudra_providers::model::Model;
    use caudra_providers::provider::provider_for_slug;
    use caudra_providers::{
        Billing, Message, RequestOptions, ThinkingConfig, Timeouts, TokenUsage,
    };
    use caudra_storage::StateDir;
    use caudra_storage::autopilot::AutopilotStopper;
    use caudra_storage::background::TaskRecord;
    use caudra_storage::sessions::{RuntimeRetry, SessionDatabase, StoredMode};
    use serde_json::{Value, json};
    use smol::LocalExecutor;
    use strum::IntoEnumIterator;
    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_agent::SteeringQueueReceiver;
    use caudra_agent::native::TaskAsk;
    use caudra_agent::session::queue::queue;
    use caudra_agent::session::session_queue::SessionQueue;
    use caudra_agent::task_guidance::GuidanceEnd;

    use super::*;
    use caudra_storage::id::{ControllerId, ItemId, MessageId};
    use caudra_storage::permission_state::PermissionLifetime;

    use crate::native::backlog::reply_bytes;
    use crate::native::intents::PLAN_NOT_ON_HOST;
    use crate::native::proxy::task_operation;
    use crate::native::rpc::{
        WireComposedRow, WirePermissionAnswer, WireRestoreMode, WireRowGrant, WireTaskOperation,
        WireTaskTarget,
    };
    use crate::native::{OperationLedger, Settled};
    use crate::policy::RUNS_CODE;
    use crate::test_support::{OFFLINE_SPEC, guidance_input, hold_task};
    use caudra_agent::native::{WirePeerDecision, WireValueChunk, WireValueRef, WireWorkAction};
    use caudra_agent::peers::{PeerCommand, PeerDecision, PeerReviewToken, STALE_REVIEW};
    use caudra_agent::session::control::WorkspaceRebindTarget;
    use caudra_config::{InboundPolicy, PermissionsConfig};
    use caudra_workspace::PlanRef;

    const SESSION_COMMANDS: usize = 38;
    const PICK_UNADOPTED: &str =
        "a link's pick must have the session put it in force once nothing runs";
    const QUEUE_REQUESTS: usize = 18;
    const GENERATION: u64 = 3;
    const OBSERVER_REACHED: &str =
        "an observing link must reach the session with nothing, not even a release as it drops";
    const CONTROLLER_LABEL: &str = "remote laptop";
    const PROMPT: &str = "rename foo to bar";
    const INTERRUPTED_TASK: &str = "brave-otter";
    const OTHER_TASK: &str = "quiet-heron";
    const TASK: &str = "task-1";
    const FORK_FAILED: &str = "the fork could not be written";
    const KNOWN_BUFFER: u64 = 7;
    const HOST_ONLY_REACHED: &str = "a host-only command reached the session";
    const SNAPSHOT_REACHED: &str = "a snapshot read reached the session as a request";
    const REUSED_REACHED: &str = "a reused operation id reached the session";
    const NO_FORK: &str = "this host adopts no fork";
    const NO_FRESH_SESSION: &str = "this host starts no fresh session";
    const TRANSITION_UNHELD: &str = "a link's transition hold must hold the session's tasks";
    const TRANSITION_HOLD_KEPT: &str =
        "a link must let go of its transition hold once released, moved or dropped";
    const MOVE_UNHELD: &str =
        "a link's transition hold must hold the session's tasks until its move takes them over";
    const RESTORE_NOTICE: &str = "Reverted 2 files";
    const QUERY_REVISION: u64 = 7;
    const PROVIDER: &str = "openai";
    const HOLDS_KEPT: &str = "a dropped link must let go of its attachment's holds";
    const INVOCATION: &str = "invocation-1";
    const NAME: &str = "review";
    const DIGEST: &str = "sha256:ab12";
    const FORM: &str = "Which branch? [main] [release]";
    const CODE_RAN: &str = "what runs code reached the session from a capped link";
    const OTHER_REQUEST: &str = "the operation reached the session as another request";
    const WORKTREE: &str = "/projects/feature";
    const REMOVAL_HOLD_KEPT: &str = "a dropped link must let go of the runs it held for a removal";
    const HOSTED_PLAN: &str = "/projects/feature/plan.md";
    const UNRESOLVED_PLAN: &str = "/elsewhere/plan.md";
    const PLAN_REFERENCE: &str = "plan-test";
    const MCP_PROMPT: &str = "github:review";
    const MCP_ARGUMENT: &str = "focus";
    const GUIDED_TASK: &str = "guided-task";
    const FIRST_GUIDANCE: &str = "check the parser";
    const SECOND_GUIDANCE: &str = "and the lexer";
    const AGENTS_GUIDANCE: &str = "the agent's own note";
    const EDITED_GUIDANCE: &str = "check the parser twice";
    const GUIDANCE_HELD: &str = "the registry holds the task";
    const UNLIKE_IN_PROCESS: &str =
        "a link's change of task guidance must land as the host's own tab's does";
    const TASK_CHANGE_REACHED_SESSION: &str =
        "a change of a task's guidance must never reach the session's queue";
    const AGENT_GUIDANCE_CHANGED: &str = "a link must never change the agent's guidance";
    const OVER_THE_LIMIT: usize = 3;
    const REPLIES_IN_BUDGET: usize = 3;
    const RAN_PAST_LIMIT: &str = "a link must run no more operations at once than its limit";
    const READ_PAST_BUDGET: &str =
        "a link must read no further request while its unwritten replies fill its budget";
    const SETTLED_UNREAD: &str = "a link must read the next request once it has room again";

    /// How a session command or queue request reaches a remote controller.
    enum Row {
        /// It is this operation.
        Remote(WireOperation),
        /// A remote controller asks for it as this other operation, for the reason given.
        Folded(WireOperation, &'static str),
        /// A remote controller asks for it as this operation, which the host serves itself and
        /// never hands the session.
        Served(WireOperation),
        /// No remote controller asks for it, for the reason given.
        HostOnly(#[expect(dead_code, reason = "the row table's reason")] &'static str),
        /// A remote controller reads it from the session's snapshot (RT6-1c).
        Snapshot(#[expect(dead_code, reason = "the row table's reason")] &'static str),
    }

    fn prompt() -> WirePrompt {
        WirePrompt {
            text: PROMPT.into(),
            ..WirePrompt::default()
        }
    }

    fn queue_item() -> QueueItemId {
        QueueItemId::new()
    }

    /// Every session command, with its remote form.
    fn session_row(kind: SessionCommandKind) -> Row {
        use SessionCommandKind as Kind;
        use WireOperation as Op;
        match kind {
            Kind::SetModel => Row::Remote(Op::SetModel {
                spec: OFFLINE_SPEC.into(),
            }),
            Kind::SetMode => Row::Remote(Op::SetMode {
                mode: StoredMode::Build,
                kept: false,
                plan: None,
            }),
            Kind::SetThinking => Row::Remote(Op::SetThinking {
                thinking: ThinkingConfig::Off.to_string(),
            }),
            Kind::SetFast => Row::Remote(Op::SetFast { fast: true }),
            Kind::Rewind => Row::Remote(Op::Rewind { message: None }),
            Kind::Revert => Row::Remote(Op::Revert {
                at: ItemId::generate().into(),
                mode: WireRestoreMode::Both,
            }),
            Kind::Unrevert => Row::Remote(Op::Unrevert),
            Kind::Fork => Row::Remote(Op::Fork { at: None }),
            Kind::Transition => Row::Remote(Op::Transition {
                transition: WireTransition::Profile {
                    name: CONTROLLER_LABEL.into(),
                },
            }),
            Kind::Aside => Row::Remote(Op::AsideStart {
                task_id: None,
                kind: WireAsideKind::Question,
                header: PROMPT.into(),
                prompt: prompt(),
            }),
            Kind::Goal => Row::Remote(Op::GoalSet {
                condition: PROMPT.into(),
            }),
            Kind::Autopilot => Row::Remote(Op::Autopilot {
                request: WireAutopilotRequest::Stop {
                    by: AutopilotStopper::Command,
                },
            }),
            Kind::Queue => Row::Remote(Op::QueuePause { paused: true }),
            Kind::GuideTask => Row::Remote(Op::GuideTask {
                task_id: TASK.into(),
                prompt: prompt(),
                interrupt: false,
            }),
            Kind::RunLearner => Row::Remote(Op::RunLearner),
            Kind::Conversation => Row::Remote(Op::RetryNow { task_id: None }),
            Kind::SwitchConversation => Row::Remote(Op::SwitchConversation {
                task_id: None,
                model: Some(OFFLINE_SPEC.into()),
                thinking: None,
            }),
            Kind::SwitchTask => Row::Remote(Op::SwitchTask {
                task_id: TASK.into(),
                model: None,
                thinking: Some(ThinkingConfig::Off.to_string()),
            }),
            Kind::SendInput => Row::Folded(
                Op::QueueSubmit {
                    prompt: prompt(),
                    admission: PromptAdmission::Queue,
                    plan_choice: None,
                    displayed: false,
                },
                "a remote prompt is a queue submit the host resolves (C5), never a client-built input",
            ),
            Kind::Compact => Row::Remote(Op::Compact),
            Kind::Run => Row::Remote(Op::Run {
                command: WireAgentCommand::CancelAll,
            }),
            Kind::CancelRun => Row::Remote(Op::CancelRun { run_id: None }),
            Kind::SetTitle => Row::Remote(Op::SetTitle {
                title: PROMPT.into(),
            }),
            Kind::Answer => Row::Remote(Op::Answer {
                request_id: TASK.into(),
                payload: PROMPT.into(),
            }),
            Kind::PermissionAnswer => Row::Remote(Op::PermissionAnswer {
                request_id: TASK.into(),
                answer: WirePermissionAnswer::AllowOnce,
            }),
            Kind::ReloadSettings => Row::Remote(Op::ReloadSettings),
            Kind::CommitSelection => Row::Remote(Op::CommitSelection {
                spec: OFFLINE_SPEC.into(),
                thinking: ThinkingConfig::Off.to_string(),
                fast: false,
            }),
            Kind::AdoptSelection => Row::HostOnly(
                "the host asks for it itself once a link's pick lands, as the link's copy cannot reach the session's loop",
            ),
            Kind::Mcp => Row::Remote(Op::Mcp {
                command: WireMcpCommand::Reconnect {
                    server: TASK.into(),
                },
            }),
            Kind::AutomationSignal => Row::Remote(Op::AutomationSignal {
                signal: WireAutomationSignal::Pause,
            }),
            Kind::Peer => Row::Remote(Op::Peer {
                command: WirePeerCommand::LeaveGroup { group: TASK.into() },
            }),
            Kind::Query => Row::Remote(Op::Query {
                query: WireQuery::SubagentHistory,
            }),
            Kind::Vacate => Row::HostOnly(
                "a removal asks the tab's own front end, which holds the session's runs on the host through HoldForRemoval",
            ),
            Kind::HoldForRemoval => Row::Remote(Op::Vacate {
                worktree: Some(PathBuf::from(WORKTREE)),
            }),
            Kind::SetPrivate => Row::Served(Op::SetPrivate { private: true }),
            Kind::HoldTransition => Row::Served(Op::HoldTransition {
                hold: true,
                workflow: true,
            }),
            Kind::SaveClientState => {
                Row::HostOnly("only the controller that opened the slot saves its state (N4)")
            }
            Kind::ClientSpend => Row::Remote(Op::ClientSpend {
                spend: WireClientSpend {
                    provider: TASK.into(),
                    account: None,
                    model: OFFLINE_SPEC.into(),
                    usage: TokenUsage::default(),
                    cost: Some(0.0),
                    billing: Billing::default(),
                },
            }),
        }
    }

    /// Every queue request, with its remote form.
    fn queue_row(kind: QueueRequestKind) -> Row {
        use QueueRequestKind as Kind;
        use WireOperation as Op;
        let id = queue_item();
        let expected_revision = Some(1);
        match kind {
            Kind::List => Row::Snapshot("the snapshot's queue section and its events"),
            Kind::WithdrawController => Row::Remote(Op::QueueWithdraw),
            Kind::Submit => Row::Remote(Op::QueueSubmit {
                prompt: prompt(),
                admission: PromptAdmission::Steer,
                plan_choice: None,
                displayed: false,
            }),
            Kind::Compact => Row::Remote(Op::QueueCompact {
                message_id: MessageId::generate(),
            }),
            Kind::Edit => Row::Remote(Op::QueueEdit {
                id,
                expected_revision,
                prompt: prompt(),
            }),
            Kind::BeginEdit => Row::Remote(Op::QueueBeginEdit {
                id,
                expected_revision,
                task_id: None,
            }),
            Kind::FinishEdit => Row::Remote(Op::QueueFinishEdit {
                id,
                expected_revision,
                prompt: prompt(),
                task_id: None,
            }),
            Kind::CancelEdit => Row::Remote(Op::QueueCancelEdit {
                id,
                expected_revision,
                task_id: None,
            }),
            Kind::Move => Row::Remote(Op::QueueMove {
                id,
                expected_revision,
                up: true,
                task_id: None,
            }),
            Kind::Remove => Row::Remote(Op::QueueRemove {
                id,
                expected_revision,
                task_id: None,
            }),
            Kind::SetAdmission => Row::Remote(Op::QueueSetAdmission {
                id,
                expected_revision,
                admission: PromptAdmission::Interrupt,
                task_id: None,
            }),
            Kind::Pause => Row::Remote(Op::QueuePause { paused: false }),
            Kind::SetDelivery => Row::Remote(Op::QueueSetDelivery {
                together: true,
                expected_revision,
                task_id: None,
            }),
            Kind::Hold => Row::Remote(Op::QueueHold {
                id,
                expected_revision,
            }),
            Kind::ControllerHold => Row::Remote(Op::ControllerHold {
                hold: WireHold::NextTurn { ready: true },
            }),
            Kind::Place | Kind::Release | Kind::Get => {
                Row::HostOnly("native v1 has no operation for it, so a remote tab refuses it")
            }
        }
    }

    /// Resolves as the host would, refusing what runs code when the link is `capped`, in the
    /// mode the session last picked.
    struct Intents {
        capped: bool,
        mode: Mutex<AgentMode>,
    }

    fn input(prompt: WirePrompt) -> AgentInput {
        AgentInput {
            paste_ranges: prompt.paste_ranges,
            message: prompt.text,
            message_id: prompt.message_id,
            mode: AgentMode::Build,
            plan: prompt.plan,
            images: prompt.images,
            documents: Vec::new(),
            mentions: prompt.mentions,
            commits: prompt.commits,
            preamble: Vec::new(),
            thinking: ThinkingConfig::Off,
            fast: false,
            prompt: prompt.prompt.map(Box::new),
            resume: false,
        }
    }

    fn session_model() -> SessionModel {
        SessionModel {
            model: Model::from_spec(OFFLINE_SPEC).expect("the offline model resolves"),
            thinking: ThinkingConfig::Off,
            fast: false,
        }
    }

    fn ready<T: Send + 'static>(value: Result<T, String>) -> Resolving<T> {
        Box::pin(future::ready(value))
    }

    impl HostIntents for Intents {
        fn prompt(&self, prompt: WirePrompt) -> Resolving<AgentInput> {
            let mode = self.mode.lock().expect("the mode lock holds").clone();
            ready(Ok(AgentInput {
                mode,
                ..input(prompt)
            }))
        }

        fn selection(&self, _: String, _: String, _: bool) -> Resolving<SessionModel> {
            ready(Ok(session_model()))
        }

        fn settings(&self) -> Resolving<SessionSettings> {
            ready(Ok(SessionSettings {
                config: AgentConfig::default(),
                prompt_profiles: Arc::default(),
                mcp: None,
            }))
        }

        fn transition(&self, transition: WireTransition) -> Resolving<Transition> {
            ready(match transition {
                WireTransition::Profile { name } => Ok(Transition::Profile {
                    name,
                    profile: None,
                }),
                WireTransition::Rebind { cwd } => {
                    Ok(Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                        cwd,
                        permissions: PermissionsConfig::default(),
                    })))
                }
            })
        }

        fn settings_change(
            &self,
            _: Option<String>,
            _: Option<String>,
        ) -> Resolving<SettingsChange> {
            ready(Ok(SettingsChange::thinking(ThinkingConfig::Off)))
        }

        fn admit_code(&self, action: &str) -> Result<(), String> {
            match self.capped {
                true => Err(format!("{action} {RUNS_CODE}")),
                false => Ok(()),
            }
        }

        fn plan(&self, plan: PlanTarget) -> Result<PlanTarget, String> {
            match plan {
                PlanTarget::Local(path) if path == Path::new(UNRESOLVED_PLAN) => {
                    Err(format!("{UNRESOLVED_PLAN} {PLAN_NOT_ON_HOST}"))
                }
                plan => Ok(plan),
            }
        }

        fn follow_mode(&self, mode: AgentMode) {
            *self.mode.lock().expect("the mode lock holds") = mode;
        }

        fn adopt_fork(&self, _: ForkedSession) -> Resolving<SessionId> {
            ready(Err(NO_FORK.into()))
        }

        fn implement(&self, _: AgentInput, _: PlanImplementation) -> Resolving<HostImplemented> {
            ready(Err(NO_FRESH_SESSION.into()))
        }

        fn buffer_action(&self, buffer: Option<u64>, _: &str, _: usize) -> Resolving<bool> {
            ready(Ok(buffer == Some(KNOWN_BUFFER)))
        }

        fn set_private(&self, _: bool) -> Resolving<()> {
            ready(Ok(()))
        }

        fn private_sessions(&self) -> Resolving<HashSet<SessionId>> {
            ready(Ok(HashSet::new()))
        }
    }

    /// Answers every read with the one value chunk it holds, over the task runtime it holds.
    struct Held(Option<BackgroundTasks>);

    fn held_chunk() -> WireChunk {
        WireChunk::Value(WireValueChunk {
            start: 0,
            text: PROMPT.into(),
        })
    }

    impl ChunkSource for Held {
        fn read(&self, _: &WireRead) -> Option<WireChunk> {
            Some(held_chunk())
        }

        fn tasks(&self) -> Option<BackgroundTasks> {
            self.0.clone()
        }

        fn workflow(&self) -> Option<WorkflowHandle> {
            None
        }

        fn hold(&self, json: String) -> WireValueRef {
            WireValueRef {
                id: 0,
                length: json.len(),
            }
        }

        fn interrupted_transcript(&self, task_id: &str) -> Option<Arc<Vec<Message>>> {
            (task_id == INTERRUPTED_TASK).then(|| Arc::new(interrupted_transcript()))
        }

        fn peer(&self) -> Option<PeerSession> {
            None
        }

        fn sent_buffer(&self, buffer_id: u64) -> bool {
            buffer_id == KNOWN_BUFFER
        }
    }

    fn interrupted_transcript() -> Vec<Message> {
        vec![Message::user(PROMPT.into())]
    }

    fn controller() -> Controller {
        Controller {
            id: ControllerId::generate(),
            label: CONTROLLER_LABEL.into(),
        }
    }

    /// A host serving one controller over a session whose requests the test answers.
    struct Host {
        rpc: Arc<HostRpc>,
        controller: Controller,
        session: Receiver<SessionRequest>,
    }

    /// One link to the host: requests in, replies out.
    struct Link {
        requests: Sender<WireRequest>,
        replies: Receiver<WireReply>,
    }

    impl Host {
        fn new() -> Self {
            Self::linked(false)
        }

        /// A host whose link's policy lets it run code unless `capped`.
        fn linked(capped: bool) -> Self {
            Self::serving(capped, None, None)
        }

        fn serving(
            capped: bool,
            tasks: Option<BackgroundTasks>,
            guidance: Option<TaskGuidance>,
        ) -> Self {
            let (control, session) = SessionController::channel(ControlCapabilities::all());
            let controller = controller();
            let rpc = Arc::new(HostRpc::new(
                Arc::new(control),
                controller.clone(),
                GENERATION,
                Arc::new(Intents {
                    capped,
                    mode: Mutex::new(AgentMode::Build),
                }),
                Arc::default(),
                Arc::new(Held(tasks)),
                guidance,
            ));
            Self {
                rpc,
                controller,
                session,
            }
        }

        fn link(&self) -> Link {
            let (requests, incoming) = flume::unbounded();
            let (outgoing, replies) = flume::unbounded();
            let rpc = Arc::clone(&self.rpc);
            smol::spawn(async move { rpc.serve(incoming, outgoing, || Ok(())).await }).detach();
            Link { requests, replies }
        }

        async fn command(&self) -> SessionCommand {
            match self.session.recv_async().await {
                Ok(SessionRequest::Command(command)) => command,
                Ok(_) => panic!("the host asked the session for something other than a command"),
                Err(_) => panic!("the host dropped the session's control"),
            }
        }

        /// Answers `command` as a session would, checking what the host stamped on it.
        fn answer(&self, command: SessionCommand) {
            let label = self.controller.label.clone();
            match command {
                SessionCommand::SetModel { reply, .. } => reply.send(Ok(session_model())),
                SessionCommand::SetMode { reply, .. } => reply.send(Ok(ModeSelected {
                    mode: AgentMode::Build,
                    model: session_model(),
                })),
                SessionCommand::SetThinking { reply, .. } => reply.send(Ok(ThinkingConfig::Off)),
                SessionCommand::Rewind { reply, .. }
                | SessionCommand::Revert { reply, .. }
                | SessionCommand::Unrevert { reply } => {
                    reply.send(Ok(Restored::unreported(RestoreOutcome::Applied)));
                }
                SessionCommand::Fork { into, reply, .. } => {
                    assert!(into.is_none(), "a remote fork named its own lease");
                    reply.send(Err(ControlError::Failed(FORK_FAILED.into())));
                }
                SessionCommand::Transition { reply, .. } => reply.send(Ok(TransitionReceipt {
                    boundary_run_id: 1,
                    rewrite_generation: 0,
                })),
                SessionCommand::Aside(AsideRequest::Start {
                    controller, reply, ..
                }) => {
                    assert_eq!(controller.as_ref(), Some(&self.controller));
                    reply.send(Ok(AsideAdmission::Busy));
                }
                SessionCommand::Aside(
                    AsideRequest::Stop { reply, .. } | AsideRequest::Forget { reply, .. },
                ) => reply.send(Ok(true)),
                SessionCommand::Goal(GoalRequest::Set { reply, .. }) => {
                    reply.send(Ok(GoalAdmission::Pending));
                }
                SessionCommand::Goal(GoalRequest::Clear { reply }) => reply.send(Ok(None)),
                SessionCommand::Goal(
                    GoalRequest::SetContinuationLimit { reply, .. }
                    | GoalRequest::Announce { reply },
                ) => reply.send(Ok(())),
                SessionCommand::Autopilot { reply, .. } => reply.send(Ok(AutopilotReceipt {
                    engaged: false,
                    goal: None,
                })),
                SessionCommand::Queue(request) => self.answer_queue(request),
                SessionCommand::GuideTask { task_id, reply, .. } => {
                    reply.send(Ok(TaskGuideReceipt {
                        task_id,
                        state: TaskGuideState::LiveSubagent,
                    }))
                }
                SessionCommand::RunLearner { reply } => reply.send(Ok(true)),
                SessionCommand::SwitchTask { reply, .. } => reply.send(Ok(TaskSwitched::Live)),
                SessionCommand::CancelRun { reply, .. } => reply.send(Ok(CancelOutcome::Idle)),
                SessionCommand::Answer { by, reply, .. }
                | SessionCommand::PermissionAnswer { by, reply, .. } => {
                    assert_eq!(by, Answerer::Controller { label });
                    reply.send(Ok(true));
                }
                SessionCommand::Conversation { reply, .. }
                | SessionCommand::SwitchConversation { reply, .. }
                | SessionCommand::SetFast { reply, .. }
                | SessionCommand::Compact { reply }
                | SessionCommand::Run { reply, .. }
                | SessionCommand::SetTitle { reply, .. }
                | SessionCommand::ReloadSettings { reply, .. }
                | SessionCommand::CommitSelection { reply, .. }
                | SessionCommand::AdoptSelection { reply }
                | SessionCommand::Mcp { reply, .. }
                | SessionCommand::AutomationSignal { reply, .. } => reply.send(Ok(())),
                SessionCommand::ClientSpend(spend) => {
                    assert_eq!(spend.purpose, LedgerPurpose::Extract);
                }
                SessionCommand::SendInput { .. }
                | SessionCommand::Vacate { .. }
                | SessionCommand::SetPrivate { .. }
                | SessionCommand::HoldTransition { .. }
                | SessionCommand::SaveClientState { .. } => panic!("{HOST_ONLY_REACHED}"),
                SessionCommand::Query { query, reply } => reply.send(Ok(Revisioned {
                    revision: QUERY_REVISION,
                    value: query_answer(&query),
                })),
                SessionCommand::HoldForRemoval { reply, .. } => reply.send(Ok(false)),
                SessionCommand::Peer { reply, .. } => reply.send(Ok(Ok(PeerAnswer::Done))),
            }
        }

        /// Answers the release of the holds of a link that dropped.
        async fn answer_release(&self) {
            let SessionCommand::Queue(QueueRequest::ControllerHold { change, reply, .. }) =
                self.command().await
            else {
                panic!("{HOLDS_KEPT}");
            };
            assert!(matches!(change, HoldChange::Release), "{HOLDS_KEPT}");
            reply.send(Ok(true));
        }

        fn answer_queue(&self, request: QueueRequest) {
            let admission = || QueueAdmission {
                outcome: QueueOutcome::Refused(QueueRefusal::Busy),
                sequence: 1,
            };
            match request {
                QueueRequest::List { .. } => panic!("{SNAPSHOT_REACHED}"),
                QueueRequest::WithdrawController { controller, reply } => {
                    assert_eq!(controller, self.controller.id);
                    reply.send(Ok(QueueWithdrawal {
                        revision: 1,
                        removed: Vec::new(),
                    }));
                }
                QueueRequest::Submit {
                    controller, reply, ..
                } => {
                    assert_eq!(controller.as_ref(), Some(&self.controller));
                    reply.send(Ok(admission()));
                }
                QueueRequest::Compact {
                    controller, reply, ..
                } => {
                    assert_eq!(controller, self.controller);
                    reply.send(Ok(admission()));
                }
                QueueRequest::BeginEdit { reply, .. } => reply.send(Ok(None)),
                QueueRequest::Remove { reply, .. } => reply.send(Ok(None)),
                QueueRequest::Edit { reply, .. }
                | QueueRequest::FinishEdit { reply, .. }
                | QueueRequest::CancelEdit { reply, .. }
                | QueueRequest::Move { reply, .. }
                | QueueRequest::SetAdmission { reply, .. }
                | QueueRequest::Place { reply, .. }
                | QueueRequest::Hold { reply, .. } => reply.send(Ok(true)),
                QueueRequest::Pause { reply, .. }
                | QueueRequest::SetDelivery { reply, .. }
                | QueueRequest::Release { reply, .. } => {
                    reply.send(Ok(()));
                }
                QueueRequest::Get { reply, .. } => reply.send(Ok(None)),
                QueueRequest::ControllerHold {
                    controller,
                    generation,
                    reply,
                    ..
                } => {
                    assert_eq!((controller, generation), (self.controller.id, GENERATION));
                    reply.send(Ok(true));
                }
            }
        }
    }

    /// Sends `operation` from a fresh client, has the session answer what reached it, and
    /// returns that command's kind with the reply the client got.
    async fn round_trip(
        host: &Host,
        link: &Link,
        ledger: &mut OperationLedger,
        operation: WireOperation,
    ) -> (SessionCommandKind, WireResult) {
        let request = ledger.begin(operation);
        let sent: WireRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).expect("a request serializes"))
                .expect("a request decodes");
        assert_eq!(sent, request);
        link.requests.send(sent).expect("the host listens");
        let command = host.command().await;
        let kind = SessionCommandKind::from(&command);
        host.answer(command);
        let reply = link.replies.recv_async().await.expect("the host replies");
        if matches!(
            kind,
            SessionCommandKind::SetModel
                | SessionCommandKind::SetMode
                | SessionCommandKind::CommitSelection
        ) {
            match host.session.try_recv() {
                Ok(SessionRequest::Command(adopting @ SessionCommand::AdoptSelection { .. })) => {
                    host.answer(adopting);
                }
                _ => panic!("{PICK_UNADOPTED}"),
            }
        }
        let read: WireReply =
            serde_json::from_slice(&serde_json::to_vec(&reply).expect("a reply serializes"))
                .expect("a reply decodes");
        match ledger.settle(read) {
            Some(Settled::Answered { op, result }) if op == request.op => (kind, result),
            settled => panic!("the reply settled {settled:?}, not {:?}", request.op),
        }
    }

    fn expected_result(operation: &WireOperation) -> bool {
        !matches!(operation, WireOperation::Fork { .. })
    }

    #[test]
    fn every_session_command_has_a_row_that_runs_on_the_host() {
        assert_eq!(SessionCommandKind::iter().count(), SESSION_COMMANDS);
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            for kind in SessionCommandKind::iter() {
                let (operation, folded) = match session_row(kind) {
                    Row::Remote(operation) => (operation, None),
                    Row::Folded(operation, why) => (operation, Some(why)),
                    Row::Served(operation) => {
                        let request = ledger.begin(operation);
                        link.requests.send(request).expect("the host listens");
                        let reply = link.replies.recv_async().await.expect("the host replies");
                        assert!(host.session.is_empty(), "{kind:?} reached the session");
                        assert_eq!(reply.result, Ok(WireOutcome::Done), "{kind:?}");
                        continue;
                    }
                    Row::HostOnly(_) | Row::Snapshot(_) => continue,
                };
                let ok = expected_result(&operation);
                let (reached, result) = round_trip(&host, &link, &mut ledger, operation).await;
                assert_eq!(
                    reached == kind,
                    folded.is_none(),
                    "{kind:?} reached the session as {reached:?}: {folded:?}"
                );
                assert_eq!(result.is_ok(), ok, "{kind:?} answered {result:?}");
            }
        });
    }

    /// R-2CREAD: a read is answered from what the link holds for the attachment, the values
    /// and frames it sent references to and the transcript a snapshot names, so no session
    /// command carries it and [`SESSION_COMMANDS`] stays as it was.
    #[test]
    fn a_chunk_read_never_reaches_the_session() {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let read = ledger.begin(WireOperation::Read {
                read: WireRead::Value {
                    reference: WireValueRef { id: 1, length: 1 },
                    start: 0,
                },
            });
            link.requests.send(read.clone()).expect("the host listens");

            let reply = link.replies.recv_async().await.expect("the host replies");

            assert_eq!(
                ledger.settle(reply),
                Some(Settled::Answered {
                    op: read.op,
                    result: Ok(WireOutcome::Chunk {
                        chunk: Some(held_chunk()),
                    }),
                })
            );
            assert!(host.session.is_empty(), "a read reached the session");
        });
    }

    fn context_snapshot() -> ContextSnapshot {
        ContextSnapshot {
            readiness: ContextReadiness::CapturedCurrentRequest,
            mode: AgentMode::ReadOnly,
            audience: ToolAudience::MAIN,
            model: ContextModel {
                spec: OFFLINE_SPEC.into(),
                provider_display_name: PROVIDER.into(),
            },
            window: ContextWindow {
                tokens: 1_000,
                reserve: ContextReserve::Enabled(100),
            },
            usage: ContextUsage {
                messages: 10,
                ..ContextUsage::default()
            },
            measured: Some(12),
            inventory: ContextInventory::default(),
        }
    }

    /// What a session answers `query` with, checking it reached the session as the controller
    /// asked it.
    fn query_answer(query: &SessionQuery) -> QueryAnswer {
        match query {
            SessionQuery::ToolsPreview(selection) => {
                assert_eq!(
                    (selection.profile.as_str(), selection.cwd.as_str()),
                    (CONTROLLER_LABEL, PROMPT)
                );
                assert_eq!(selection.mode, AgentMode::ReadOnly);
                assert_eq!(selection.model.spec(), OFFLINE_SPEC);
                QueryAnswer::ToolsPreview(Some(Arc::new(context_snapshot())))
            }
            SessionQuery::Context(key) => {
                assert_eq!(key, &ContextKey::task(TASK));
                QueryAnswer::Context(Some(Arc::new(context_snapshot())))
            }
            SessionQuery::SubagentHistory => QueryAnswer::SubagentHistory(
                SubagentHistoryStore::seeded(HashMap::from([(
                    TASK.to_owned(),
                    Arc::new(vec![Message::user(PROMPT.into())]),
                )]))
                .snapshot(),
            ),
            SessionQuery::RequestPrefix(task) => {
                assert_eq!(task.as_deref(), Some(TASK));
                QueryAnswer::RequestPrefix(BoundPrefix::Task(Arc::new(RequestPrefix {
                    provider: Arc::from(
                        provider_for_slug(PROVIDER, Timeouts::default())
                            .expect("the provider builds"),
                    ),
                    model: Model::from_spec(OFFLINE_SPEC).expect("the offline model resolves"),
                    system: PROMPT.into(),
                    tools: Value::Array(Vec::new()),
                    opts: RequestOptions::default(),
                    cache_key: None,
                    plan: None,
                })))
            }
            SessionQuery::PendingRequest(request_id) => {
                assert_eq!(request_id, TASK);
                QueryAnswer::PendingRequest(None)
            }
        }
    }

    #[test_case(WireQuery::ToolsPreview {
        profile: CONTROLLER_LABEL.into(),
        model: OFFLINE_SPEC.into(),
        chat_model: OFFLINE_SPEC.into(),
        thinking: ThinkingConfig::Off.to_string(),
        mode: WireSelectedMode::ReadOnly,
        session_plan: false,
        cwd: PROMPT.into(),
    }, SessionQuery::ToolsPreview(Box::new(ToolsPreviewSelection {
        profile: CONTROLLER_LABEL.into(),
        model: session_model().model,
        chat_model: session_model().model,
        thinking: ThinkingConfig::Off,
        mode: AgentMode::ReadOnly,
        session_plan: false,
        cwd: PROMPT.into(),
    })) ; "tools_preview")]
    #[test_case(WireQuery::Context { task_id: Some(TASK.into()) },
        SessionQuery::Context(ContextKey::task(TASK)) ; "context")]
    #[test_case(WireQuery::SubagentHistory, SessionQuery::SubagentHistory ; "subagent_history")]
    #[test_case(WireQuery::RequestPrefix { task_id: Some(TASK.into()) },
        SessionQuery::RequestPrefix(Some(TASK.into())) ; "request_prefix")]
    #[test_case(WireQuery::PendingRequest { request_id: TASK.into() },
        SessionQuery::PendingRequest(TASK.into()) ; "pending_request")]
    fn a_query_reads_on_the_host_and_answers_with_the_revision_it_read(
        query: WireQuery,
        asked: SessionQuery,
    ) {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let (reached, result) =
                round_trip(&host, &link, &mut ledger, WireOperation::Query { query }).await;
            assert_eq!(reached, SessionCommandKind::Query);
            let expected = WireOutcome::from(Revisioned {
                revision: QUERY_REVISION,
                value: query_answer(&asked),
            });
            assert_eq!(result, Ok(expected));
        });
    }

    fn pause() -> WireOperation {
        WireOperation::QueuePause { paused: true }
    }

    #[test]
    fn a_dropped_operation_is_checked_and_never_sent_again() {
        smol::block_on(async {
            let host = Host::new();
            let mut ledger = OperationLedger::default();
            let first = host.link();
            let request = ledger.begin(pause());
            first
                .requests
                .send(request.clone())
                .expect("the host listens");
            let command = host.command().await;
            drop(first);
            assert_eq!(ledger.dropped(), vec![request.op]);
            host.answer(command);
            host.answer_release().await;

            let second = host.link();
            let checks = ledger.reconnected();
            assert_eq!(
                checks
                    .iter()
                    .map(|check| &check.operation)
                    .collect::<Vec<_>>(),
                vec![&WireOperation::Status { of: request.op }]
            );
            for check in checks {
                second.requests.send(check).expect("the host listens");
            }
            let reply = second.replies.recv_async().await.expect("the host replies");
            assert_eq!(
                ledger.settle(reply),
                Some(Settled::Answered {
                    op: request.op,
                    result: Ok(WireOutcome::Done),
                })
            );
            assert_eq!(ledger.unknown().count(), 0);
            assert!(host.session.is_empty(), "the check ran the operation again");
        });
    }

    /// Lands a hold change that reached the session on `queue`, as a runtime does.
    fn change_holds(command: SessionCommand, queue: &SessionQueue) {
        let SessionCommand::Queue(QueueRequest::ControllerHold {
            controller,
            generation,
            change,
            reply,
        }) = command
        else {
            panic!("{HOLDS_KEPT}");
        };
        reply.send(Ok(queue.change_holds(controller, generation, change)));
    }

    #[test]
    fn a_dropped_link_lets_go_of_its_controllers_holds_only() {
        smol::block_on(async {
            let host = Host::new();
            let queue = SessionQueue::new(queue().0, Arc::default(), Arc::new(|| None));
            let staying = ControllerId::generate();
            queue.allow_next_turn(staying, false);
            let (requests, incoming) = flume::unbounded();
            let (outgoing, replies) = flume::unbounded();
            let rpc = Arc::clone(&host.rpc);
            let served = smol::spawn(async move { rpc.serve(incoming, outgoing, || Ok(())).await });
            let mut ledger = OperationLedger::default();
            requests
                .send(ledger.begin(WireOperation::ControllerHold {
                    hold: WireHold::NextTurn { ready: false },
                }))
                .expect("the host listens");
            change_holds(host.command().await, &queue);
            replies.recv_async().await.expect("the host replies");

            drop(requests);
            future::or(async { change_holds(host.command().await, &queue) }, served).await;
            let held_by_the_other = queue.turn_held();
            queue.allow_next_turn(staying, true);

            assert!(
                held_by_the_other,
                "a dropped link let go of another controller's hold"
            );
            assert!(!queue.turn_held(), "{HOLDS_KEPT}");
        });
    }

    #[test]
    fn a_reused_operation_id_is_refused_and_never_runs() {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let earlier = ledger.begin(pause());
            let later = ledger.begin(pause());
            link.requests.send(later.clone()).expect("the host listens");
            host.answer(host.command().await);
            link.replies.recv_async().await.expect("the host replies");
            for reused in [later, earlier] {
                let op = reused.op;
                link.requests.send(reused).expect("the host listens");
                let reply = future::or(
                    async { link.replies.recv_async().await.expect("the host replies") },
                    async {
                        host.command().await;
                        panic!("{REUSED_REACHED}")
                    },
                )
                .await;
                assert_eq!(reply.result, Err(WireControlError::Duplicate { op }));
            }
        });
    }

    /// Sends `operations` over a link served on `served`, which runs only as the test ticks it,
    /// and returns the link.
    fn flooded(host: &Host, served: &LocalExecutor<'_>, operations: Vec<WireOperation>) -> Link {
        let (requests, incoming) = flume::unbounded();
        let (outgoing, replies) = flume::unbounded();
        let mut ledger = OperationLedger::default();
        for operation in operations {
            requests
                .send(ledger.begin(operation))
                .expect("the host listens");
        }
        let rpc = Arc::clone(&host.rpc);
        served
            .spawn(async move { rpc.serve(incoming, outgoing, || Ok(())).await })
            .detach();
        while served.try_tick() {}
        Link { requests, replies }
    }

    /// FU-NATIVEBOUNDS: a link runs at most its limit of operations at once and reads the
    /// next request only once one of them settled.
    #[test]
    fn a_link_that_floods_requests_runs_no_more_than_its_limit_at_once() {
        let host = Host::new();
        let limit = LinkLimits::default().operations;
        let served = LocalExecutor::new();
        let link = flooded(&host, &served, vec![pause(); limit + OVER_THE_LIMIT]);
        let reached = host.session.len();

        host.answer(smol::block_on(host.command()));
        smol::block_on(link.replies.recv_async()).expect("the host replies");
        while served.try_tick() {}

        assert_eq!(reached, limit, "{RAN_PAST_LIMIT}");
        assert_eq!(link.requests.len(), OVER_THE_LIMIT - 1, "{SETTLED_UNREAD}");
        assert_eq!(host.session.len(), limit, "{RAN_PAST_LIMIT}");
    }

    /// FU-NATIVEBOUNDS: a link whose replies go unwritten reads no further request once they
    /// fill its budget, and reads on as the writer lets go of them.
    #[test]
    fn a_link_whose_replies_go_unwritten_stops_reading_at_its_budget() {
        let reply = reply_bytes(&WireReply {
            op: OperationId(1),
            result: Ok(WireOutcome::Chunk {
                chunk: Some(held_chunk()),
            }),
        });
        let mut host = Host::new();
        host.rpc = Arc::new(
            Arc::into_inner(host.rpc)
                .expect("nothing else holds the host")
                .limited(LinkLimits {
                    operations: 1,
                    reply_bytes: REPLIES_IN_BUDGET * reply,
                }),
        );
        let read = WireOperation::Read {
            read: WireRead::Value {
                reference: WireValueRef { id: 1, length: 1 },
                start: 0,
            },
        };
        let served = LocalExecutor::new();
        let link = flooded(
            &host,
            &served,
            vec![read; REPLIES_IN_BUDGET + OVER_THE_LIMIT],
        );
        for _ in 0..REPLIES_IN_BUDGET {
            smol::block_on(served.run(link.replies.recv_async())).expect("the host replies");
        }
        while served.try_tick() {}
        let unread = link.requests.len();

        host.rpc.written(reply);
        smol::block_on(served.run(link.replies.recv_async())).expect("the host replies");
        while served.try_tick() {}

        assert_eq!(unread, OVER_THE_LIMIT, "{READ_PAST_BUDGET}");
        assert_eq!(link.requests.len(), OVER_THE_LIMIT - 1, "{SETTLED_UNREAD}");
    }

    #[test]
    fn a_status_check_on_an_operation_the_host_never_saw_is_unknown() {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let never_sent = ledger.begin(pause()).op;
            ledger.dropped();
            for check in ledger.reconnected() {
                link.requests.send(check).expect("the host listens");
            }
            let reply = link.replies.recv_async().await.expect("the host replies");
            assert_eq!(
                ledger.settle(reply),
                Some(Settled::Unknown { op: never_sent })
            );
        });
    }

    /// R-CBOUNDS: a peer read changes nothing, so the host keeps no answer of it for a status
    /// check, as for a chunk read. A check after the link dropped finds its outcome unknown.
    #[test]
    fn a_peer_read_leaves_no_outcome_for_a_status_check() {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let read = ledger.begin(WireOperation::PeerRead {
                read: WirePeerRead::HistoryVersion,
            });
            let read_op = read.op;
            link.requests.send(read).expect("the host listens");
            link.replies.recv_async().await.expect("the host replies");

            link.requests
                .send(ledger.begin(WireOperation::Status { of: read_op }))
                .expect("the host listens");
            let checked = link.replies.recv_async().await.expect("the host replies");

            assert_eq!(
                checked.result,
                Ok(WireOutcome::Status {
                    status: WireOperationStatus::Unknown
                })
            );
        });
    }

    /// A remote restore's reply carries what the runtime that ran it left for the tab to follow.
    #[test]
    fn a_restore_reply_carries_the_report_its_runtime_left() {
        let head = ItemId::generate();
        let report = || RestoreReport {
            notice: Some(RESTORE_NOTICE.into()),
            files_moved: true,
            history_head: Some(head),
            pending_revert: None,
            conversation: None,
        };
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let request = ledger.begin(WireOperation::Unrevert);
            link.requests.send(request).expect("the host listens");
            let SessionCommand::Unrevert { reply } = host.command().await else {
                panic!("an unrevert reached the session as another command");
            };
            reply.send(Ok(Restored {
                outcome: RestoreOutcome::Applied,
                report: Some(report()),
            }));
            let reply = link.replies.recv_async().await.expect("the host replies");
            assert_eq!(
                reply.result,
                Ok(WireOutcome::Restored(Box::new(WireRestored {
                    outcome: RestoreOutcome::Applied.into(),
                    report: Some(report().into()),
                })))
            );
        });
    }

    #[test]
    fn every_queue_request_has_a_row_that_runs_on_the_host() {
        assert_eq!(QueueRequestKind::iter().count(), QUEUE_REQUESTS);
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            for kind in QueueRequestKind::iter() {
                let Row::Remote(operation) = queue_row(kind) else {
                    continue;
                };
                link.requests
                    .send(ledger.begin(operation))
                    .expect("the host listens");
                let SessionCommand::Queue(request) = host.command().await else {
                    panic!("{kind:?} reached the session as another command");
                };
                assert_eq!(QueueRequestKind::from(&request), kind);
                host.answer_queue(request);
                let reply = link.replies.recv_async().await.expect("the host replies");
                assert!(
                    matches!(
                        ledger.settle(reply),
                        Some(Settled::Answered { result: Ok(_), .. })
                    ),
                    "{kind:?} was not answered"
                );
            }
        });
    }

    fn task_card() -> TaskCard {
        serde_json::from_value(serde_json::json!({
            "task_id": TASK, "invocation_id": INVOCATION, "call_id": "c", "root_call_id": "c",
            "label": PROMPT, "state": "killed", "background": true, "mode": "build",
            "generation": GENERATION, "created_at": 0, "updated_at": 0,
        }))
        .expect("a task card reads")
    }

    /// Sends `operation` from a fresh link, has `answer` answer the request it became, and
    /// returns what the client got.
    async fn requested(
        host: &Host,
        operation: WireOperation,
        answer: impl FnOnce(SessionRequest),
    ) -> WireResult {
        let link = host.link();
        let mut ledger = OperationLedger::default();
        link.requests
            .send(ledger.begin(operation))
            .expect("the host listens");
        answer(
            host.session
                .recv_async()
                .await
                .expect("the host keeps its control"),
        );
        link.replies
            .recv_async()
            .await
            .expect("the host replies")
            .result
    }

    /// What the host answers `operation` with when it never reaches the session.
    async fn refused(host: &Host, operation: WireOperation) -> WireResult {
        let link = host.link();
        let mut ledger = OperationLedger::default();
        link.requests
            .send(ledger.begin(operation))
            .expect("the host listens");
        let result = link
            .replies
            .recv_async()
            .await
            .expect("the host replies")
            .result;
        assert!(host.session.is_empty(), "{CODE_RAN}");
        result
    }

    #[test_case(WireTaskOperation::Kill ; "kill")]
    #[test_case(WireTaskOperation::Promote ; "promote")]
    fn a_task_operation_reaches_the_session_as_the_run_it_names(operation: WireTaskOperation) {
        let target = WireTaskTarget {
            task_id: TASK.into(),
            invocation_id: INVOCATION.into(),
            generation: GENERATION,
        };
        smol::block_on(async {
            let host = Host::new();
            let asked = WireOperation::Task {
                target: target.clone(),
                operation,
            };

            let result = requested(&host, asked, |request| {
                let SessionRequest::Task {
                    target: reached,
                    operation: operated,
                    reply,
                } = request
                else {
                    panic!("{OTHER_REQUEST}");
                };
                assert_eq!(
                    (
                        WireTaskTarget::from(reached),
                        WireTaskOperation::from(operated)
                    ),
                    (target, operation)
                );
                reply.send(Ok(task_card()));
            })
            .await;

            assert_eq!(
                result,
                Ok(WireOutcome::Task {
                    card: Box::new(task_card())
                })
            );
        });
    }

    /// R-4CTASKARCHIVE: a shell stop reaches the session as the stop it names, behind the gate a
    /// kill takes there, and answers as the session answered.
    #[test_case(|| Ok(()) ; "stopped")]
    #[test_case(|| Err(ControlError::StaleTask) ; "stale")]
    fn a_shell_stop_reaches_the_session_as_the_command_it_names(
        answered: fn() -> Result<(), ControlError>,
    ) {
        smol::block_on(async {
            let host = Host::new();
            let asked = WireOperation::ShellStop {
                execution_id: INVOCATION.into(),
            };
            let expected = answered().map(done).map_err(WireControlError::from);

            let result = requested(&host, asked, |request| {
                let SessionRequest::ShellStop {
                    execution_id,
                    reply,
                } = request
                else {
                    panic!("{OTHER_REQUEST}");
                };
                assert_eq!(execution_id, INVOCATION);
                reply.send(answered());
            })
            .await;

            assert_eq!(result, expected);
        });
    }

    /// R-4CRESUME: a resume of interrupted work reaches the session as that request, behind the
    /// gate a kill takes there, and answers as the session answered.
    #[test_case(|| Ok(()) ; "resumed")]
    #[test_case(|| Err(ControlError::Failed(NOTHING_AWAITS_RESUME.into())) ; "nothing_awaits")]
    fn a_resume_of_interrupted_work_reaches_the_session_as_the_request_it_names(
        answered: fn() -> Result<(), ControlError>,
    ) {
        smol::block_on(async {
            let host = Host::new();
            let expected = answered().map(done).map_err(WireControlError::from);

            let result = requested(&host, WireOperation::ResumeInterrupted, |request| {
                let SessionRequest::ResumeInterrupted { reply } = request else {
                    panic!("{OTHER_REQUEST}");
                };
                reply.send(answered());
            })
            .await;

            assert_eq!(result, expected);
        });
    }

    const HISTORY: usize = 0;
    const STATUS: usize = 1;
    const TRANSCRIPT: usize = 2;
    const SHELL_OUTPUT: usize = 3;
    const HISTORY_BEFORE: usize = 4;

    fn first_record() -> BackgroundCursor {
        BackgroundCursor {
            sequence: 1,
            invocation_id: INVOCATION.into(),
        }
    }

    fn task_reads() -> [WireQuery; 5] {
        [
            WireQuery::TaskHistory { before: None },
            WireQuery::TaskStatus { id: TASK.into() },
            WireQuery::TaskTranscript {
                invocation: INVOCATION.into(),
            },
            WireQuery::ShellOutput {
                execution_id: INVOCATION.into(),
            },
            WireQuery::TaskHistory {
                before: Some(first_record()),
            },
        ]
    }

    /// What a tab of the host reads of `tasks` for the read at `index` of [`task_reads`].
    async fn read_in_process(
        tasks: &BackgroundTasks,
        index: usize,
    ) -> Result<WireQueryAnswer, String> {
        let archive = TaskArchive(tasks);
        Ok(match index {
            HISTORY => WireQueryAnswer::TaskHistory {
                page: WireTaskPage::of(archive.page(None).await?),
            },
            STATUS => WireQueryAnswer::TaskStatus {
                card: Box::new(archive.status(TASK).await?),
            },
            HISTORY_BEFORE => WireQueryAnswer::TaskHistory {
                page: WireTaskPage::of(archive.page(Some(first_record())).await?),
            },
            TRANSCRIPT => WireQueryAnswer::TaskTranscript {
                transcript: wire_transcript(archive.transcript(INVOCATION).await?),
            },
            _ => WireQueryAnswer::ShellOutput {
                output: WireShellOutput::of(&archive.shell_output(INVOCATION).await?),
            },
        })
    }

    async fn task_runtime(temp: &TempDir) -> BackgroundTasks {
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(OFFLINE_SPEC, temp.path().to_str().unwrap());
        session.save(&dir).unwrap();
        let card = task_card();
        let record = TaskRecord {
            payload: Default::default(),
            owner: Default::default(),
            created_at: 1,
            updated_at: 1,
            sequence: 1,
            task_id: card.task_id.to_string(),
            invocation_id: card.invocation_id.to_string(),
            root_call_id: card.root_call_id.to_string(),
            generation: GENERATION,
            state: card.state.clone(),
            background: true,
            receipt_accepted: true,
            mode: card.mode.clone(),
            request: Value::Null,
            outcome: Some(json!({ "result": PROMPT })),
            output_ref: None,
            spec: Value::Null,
            events: Vec::new(),
        };
        let database = SessionDatabase::open(&dir).unwrap();
        database.save_background_task(session.id, &record).unwrap();
        database
            .archive_background_task_runtime(
                session.id,
                &record,
                &RuntimeRetry::new(None, &|| false),
            )
            .unwrap();
        BackgroundTasks::spawn(dir, session.id).await.unwrap()
    }

    /// R-4CTASKARCHIVE: the link reads the session's task runtime itself, as a tab of the host
    /// reads its own, and never asks the session.
    #[test_case(HISTORY ; "history")]
    #[test_case(HISTORY_BEFORE ; "history_before")]
    #[test_case(STATUS ; "status")]
    #[test_case(TRANSCRIPT ; "transcript")]
    #[test_case(SHELL_OUTPUT ; "shell_output")]
    fn a_task_read_answers_what_the_hosts_runtime_holds(index: usize) {
        smol::block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let tasks = task_runtime(&temp).await;
            let host = Host::serving(false, Some(tasks.clone()), None);
            let query = task_reads()[index].clone();
            let expected = match read_in_process(&tasks, index).await {
                Ok(answer) => Ok(WireOutcome::Query {
                    revision: tasks.snapshot().revision(),
                    answer: Box::new(answer),
                }),
                Err(message) => Err(WireControlError::Failed { message }),
            };

            assert_eq!(
                refused(&host, WireOperation::Query { query }).await,
                expected
            );
            tasks.shutdown().await.unwrap();
        });
    }

    /// A remote tab reads an interrupted task's transcript from what the session's reopening
    /// kept, as the host tab shows it in the task's chat.
    #[test_case(INTERRUPTED_TASK => true ; "kept")]
    #[test_case(OTHER_TASK => false ; "not_interrupted")]
    fn an_interrupted_tasks_transcript_reads_what_the_reopening_kept(task_id: &str) -> bool {
        smol::block_on(async {
            let host = Host::new();
            let kept = task_id == INTERRUPTED_TASK;
            let query = WireQuery::InterruptedTranscript {
                task_id: task_id.into(),
            };

            assert_eq!(
                refused(&host, WireOperation::Query { query }).await,
                Ok(WireOutcome::Query {
                    revision: REOPENED_REVISION,
                    answer: Box::new(WireQueryAnswer::TaskTranscript {
                        transcript: wire_transcript(kept.then(interrupted_transcript)),
                    }),
                })
            );
            kept
        })
    }

    #[test_case(HISTORY ; "history")]
    #[test_case(SHELL_OUTPUT ; "shell_output")]
    fn a_task_read_without_a_task_runtime_fails_as_the_tui_does(index: usize) {
        smol::block_on(async {
            let host = Host::new();
            let query = task_reads()[index].clone();
            assert_eq!(
                refused(&host, WireOperation::Query { query }).await,
                Err(WireControlError::Failed {
                    message: TASK_UNAVAILABLE.into()
                })
            );
        });
    }

    #[test_case(Ok(WorkflowResponse::Acked(true)) ; "an_answer")]
    #[test_case(Err(WorkflowError::UnknownRun { run_id: NAME.into() }) ; "a_typed_refusal")]
    fn a_workflow_request_answers_as_the_runtime_answered(
        answered: Result<WorkflowResponse, WorkflowError>,
    ) {
        let asked = WorkflowRequest::AckCompletion {
            run_id: NAME.into(),
            revision: QUERY_REVISION,
        };
        smol::block_on(async {
            let host = Host::new();

            let result = requested(
                &host,
                WireOperation::Workflow {
                    request: asked.clone(),
                },
                |request| {
                    let SessionRequest::Workflow { request, reply } = request else {
                        panic!("{OTHER_REQUEST}");
                    };
                    assert_eq!(request, asked);
                    reply.send(answered.clone().map_err(ControlError::Workflow));
                },
            )
            .await;

            assert_eq!(result, Ok(WireOutcome::Workflow { result: answered }));
        });
    }

    #[test_case(Ok(AutomationResponse::State { revision: QUERY_REVISION }) ; "an_answer")]
    #[test_case(Err(AutomationError::UnknownAutomation { name: NAME.into() }) ; "a_typed_refusal")]
    fn an_automation_request_answers_as_the_runtime_answered(
        answered: Result<AutomationResponse, AutomationError>,
    ) {
        let asked = AutomationRequest::ClearState {
            name: NAME.into(),
            expected_revision: QUERY_REVISION,
        };
        smol::block_on(async {
            let host = Host::new();

            let result = requested(
                &host,
                WireOperation::Automation {
                    request: asked.clone(),
                },
                |request| {
                    let SessionRequest::Automation { request, reply } = request else {
                        panic!("{OTHER_REQUEST}");
                    };
                    assert_eq!(request, asked);
                    reply.send(answered.clone().map_err(ControlError::Automation));
                },
            )
            .await;

            assert_eq!(result, Ok(WireOutcome::Automation { result: answered }));
        });
    }

    fn workflow(request: WorkflowRequest) -> WireOperation {
        WireOperation::Workflow { request }
    }

    fn automation(request: AutomationRequest) -> WireOperation {
        WireOperation::Automation { request }
    }

    fn autopilot(request: WireAutopilotRequest) -> WireOperation {
        WireOperation::Autopilot { request }
    }

    fn named(action: &str) -> String {
        format!("{action} {NAME}")
    }

    /// Hiding the session from the host's other clients, or showing it again, changes who
    /// reaches the host's session, so only a link whose policy lets it run shell commands asks
    /// it, and the host serves it without the session.
    #[test_case(true ; "private")]
    #[test_case(false ; "public")]
    fn privacy_needs_a_link_that_may_run_shell_commands(private: bool) {
        smol::block_on(async {
            let operation = WireOperation::SetPrivate { private };

            let capped = refused(&Host::linked(true), operation.clone()).await;
            let uncapped = refused(&Host::new(), operation).await;

            assert_eq!(
                capped,
                Err(WireControlError::Refused {
                    message: format!("{CHANGE_PRIVACY} {RUNS_CODE}"),
                })
            );
            assert_eq!(uncapped, Ok(WireOutcome::Done));
        });
    }

    /// Holding the session's runs for a removal comes before the removal deletes the session's
    /// files on the host, so a link whose policy keeps it from running shell commands is
    /// refused before the session hears of it.
    #[test]
    fn a_removal_needs_a_link_that_may_run_shell_commands() {
        smol::block_on(async {
            let capped = refused(
                &Host::linked(true),
                WireOperation::Vacate {
                    worktree: Some(PathBuf::from(WORKTREE)),
                },
            )
            .await;

            assert_eq!(
                capped,
                Err(WireControlError::Refused {
                    message: format!("{VACATE_WORKTREE} {RUNS_CODE}"),
                })
            );
        });
    }

    fn planning(plan: PlanTarget) -> WireOperation {
        WireOperation::SetMode {
            mode: StoredMode::Plan,
            kept: false,
            plan: Some(plan),
        }
    }

    fn prompted(plan: PlanTarget) -> WireOperation {
        WireOperation::QueueSubmit {
            prompt: WirePrompt {
                text: PROMPT.into(),
                plan: Some(plan),
                ..WirePrompt::default()
            },
            admission: PromptAdmission::Queue,
            plan_choice: None,
            displayed: false,
        }
    }

    fn hosted_plan() -> PlanTarget {
        PlanTarget::Local(PathBuf::from(HOSTED_PLAN))
    }

    fn plan_reference() -> PlanTarget {
        PlanTarget::Remote(PlanRef::new(PLAN_REFERENCE).unwrap())
    }

    /// The plan a request carries to the session.
    fn carried_plan(request: SessionRequest) -> Option<PlanTarget> {
        match request {
            SessionRequest::Command(SessionCommand::SetMode { plan, .. }) => plan,
            SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(input),
                ..
            })) => input.plan,
            _ => None,
        }
    }

    /// What the session hears of `operation` on `host`.
    async fn planned_on(host: &Host, operation: WireOperation) -> Option<PlanTarget> {
        let mut carried = None;
        requested(host, operation, |request| carried = carried_plan(request))
            .await
            .ok();
        carried
    }

    /// The session reads and writes a plan file a controller names on the host, so only a
    /// link whose policy lets it run shell commands names one, in a prompt or a mode.
    #[test_case(planning ; "mode")]
    #[test_case(prompted ; "prompt")]
    fn a_plan_file_needs_a_link_that_may_run_shell_commands(
        operation: fn(PlanTarget) -> WireOperation,
    ) {
        smol::block_on(async {
            let capped = refused(&Host::linked(true), operation(hosted_plan())).await;
            let uncapped = planned_on(&Host::new(), operation(hosted_plan())).await;

            assert_eq!(
                capped,
                Err(WireControlError::Refused {
                    message: format!("{PLAN_IN_FILE} {RUNS_CODE}"),
                })
            );
            assert_eq!(uncapped, Some(hosted_plan()));
        });
    }

    /// A plan the host keeps by reference reaches the session from any link.
    #[test_case(planning ; "mode")]
    #[test_case(prompted ; "prompt")]
    fn a_plan_reference_needs_no_link_that_may_run_shell_commands(
        operation: fn(PlanTarget) -> WireOperation,
    ) {
        smol::block_on(async {
            let carried = planned_on(&Host::linked(true), operation(plan_reference())).await;

            assert_eq!(carried, Some(plan_reference()));
        });
    }

    /// A plan the host does not resolve as it resolves the session's own is refused before
    /// the session hears of it.
    #[test_case(planning(PlanTarget::Local(PathBuf::from(UNRESOLVED_PLAN))) ; "mode")]
    #[test_case(prompted(PlanTarget::Local(PathBuf::from(UNRESOLVED_PLAN))) ; "prompt")]
    fn a_plan_the_host_does_not_resolve_is_refused(operation: WireOperation) {
        smol::block_on(async {
            let answered = refused(&Host::new(), operation).await;

            assert_eq!(
                answered,
                Err(WireControlError::Refused {
                    message: format!("{UNRESOLVED_PLAN} {PLAN_NOT_ON_HOST}"),
                })
            );
        });
    }

    /// The mode a queued prompt carries to the session.
    fn queued_mode(request: SessionRequest) -> Option<AgentMode> {
        match request {
            SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(input),
                ..
            })) => Some(input.mode),
            _ => None,
        }
    }

    /// A tab toggles its mode and queues a prompt at once: the host resolves the prompt only
    /// once the session answered the pick, so it runs in the mode the tab picked.
    #[test]
    fn a_prompt_asked_after_a_pick_runs_in_the_picked_mode() {
        let host = Host::new();
        let picked = AgentMode::RemotePlan(PlanRef::new(PLAN_REFERENCE).unwrap());
        let served = LocalExecutor::new();
        let (requests, incoming) = flume::unbounded();
        let (outgoing, _replies) = flume::unbounded();
        let mut ledger = OperationLedger::default();
        for operation in [
            planning(plan_reference()),
            WireOperation::QueueSubmit {
                prompt: WirePrompt {
                    text: PROMPT.into(),
                    ..WirePrompt::default()
                },
                admission: PromptAdmission::Queue,
                plan_choice: None,
                displayed: false,
            },
        ] {
            requests
                .send(ledger.begin(operation))
                .expect("the host listens");
        }
        let rpc = Arc::clone(&host.rpc);
        let _serving = served.spawn(async move { rpc.serve(incoming, outgoing, || Ok(())).await });
        while served.try_tick() {}

        let Ok(SessionRequest::Command(SessionCommand::SetMode { reply, .. })) =
            host.session.try_recv()
        else {
            panic!("{OTHER_REQUEST}");
        };
        reply.send(Ok(ModeSelected {
            mode: picked.clone(),
            model: session_model(),
        }));
        let mode = smol::block_on(served.run(async {
            loop {
                let request = host
                    .session
                    .recv_async()
                    .await
                    .expect("the host keeps its control");
                if let Some(mode) = queued_mode(request) {
                    break mode;
                }
            }
        }));

        assert_eq!(mode, picked);
    }

    fn mcp_prompt() -> McpPromptRef {
        McpPromptRef {
            qualified_name: MCP_PROMPT.into(),
            arguments: [(MCP_ARGUMENT.into(), PROMPT.into())].into(),
        }
    }

    fn mcp_prompted() -> WireOperation {
        WireOperation::QueueSubmit {
            prompt: WirePrompt {
                text: PROMPT.into(),
                prompt: Some(mcp_prompt()),
                ..WirePrompt::default()
            },
            admission: PromptAdmission::Queue,
            plan_choice: None,
            displayed: false,
        }
    }

    /// R-6PREAMBLE: the host's own MCP servers expand an MCP prompt a controller picks, so
    /// only a link whose policy lets it run shell commands names one, and the session gets it.
    #[test]
    fn an_mcp_prompt_needs_a_link_that_may_run_shell_commands() {
        smol::block_on(async {
            let capped = refused(&Host::linked(true), mcp_prompted()).await;
            let mut carried = None;
            requested(&Host::new(), mcp_prompted(), |request| {
                if let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit {
                    prompt: QueuePrompt::Prepared(input),
                    ..
                })) = request
                {
                    carried = input.prompt;
                }
            })
            .await
            .ok();

            assert_eq!(
                capped,
                Err(WireControlError::Refused {
                    message: format!("{RUN_MCP_PROMPT} {RUNS_CODE}"),
                })
            );
            assert_eq!(carried.as_deref(), Some(&mcp_prompt()));
        });
    }

    /// A link that drops while it holds the session's runs for a removal lets go of them, as
    /// it lets go of its other holds, so the session starts what it held.
    #[test]
    fn a_dropped_link_lets_go_of_the_runs_it_held_for_a_removal() {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let holding = WireOperation::Vacate {
                worktree: Some(PathBuf::from(WORKTREE)),
            };
            let (_, held) = round_trip(&host, &link, &mut ledger, holding).await;

            drop(link);
            host.answer_release().await;
            let lifted = host.command().await;

            assert_eq!(held, Ok(WireOutcome::Flag { value: false }));
            assert!(
                matches!(
                    lifted,
                    SessionCommand::HoldForRemoval { worktree: None, .. }
                ),
                "{REMOVAL_HOLD_KEPT}"
            );
        });
    }

    /// An observing link is refused every operation that would change the session, which
    /// never hears of it, still reads, and has nothing to let go of when it drops.
    #[test]
    fn an_observing_link_only_reads_and_holds_nothing() {
        smol::block_on(async {
            let host = Host::new();
            let rpc = Arc::into_inner(host.rpc).unwrap().read_only(true);
            let (requests, incoming) = flume::unbounded();
            let (outgoing, replies) = flume::unbounded();
            let mut ledger = OperationLedger::default();
            let titled = ledger.begin(WireOperation::SetTitle {
                title: PROMPT.into(),
            });
            let read = ledger.begin(WireOperation::Read {
                read: WireRead::Value {
                    reference: WireValueRef { id: 1, length: 1 },
                    start: 0,
                },
            });
            let serving =
                smol::spawn(async move { rpc.serve(incoming, outgoing, || Ok(())).await });
            let mut answered = HashMap::new();
            for request in [&titled, &read] {
                requests.send(request.clone()).expect("the host listens");
                let reply = replies.recv_async().await.expect("the host replies");
                answered.insert(reply.op, reply.result);
            }

            drop(requests);
            let reached = future::or(
                async {
                    serving.await;
                    None
                },
                async { host.session.recv_async().await.ok() },
            )
            .await;

            assert!(reached.is_none(), "{OBSERVER_REACHED}");
            assert_eq!(
                answered[&titled.op],
                Err(WireControlError::Refused {
                    message: OBSERVING.into(),
                })
            );
            assert_eq!(
                answered[&read.op],
                Ok(WireOutcome::Chunk {
                    chunk: Some(held_chunk()),
                })
            );
        });
    }

    /// How a link lets go of the hold it took for its tab's workspace transition.
    enum TransitionRelease {
        Asked,
        Moved,
        Dropped,
    }

    fn holding_transition(hold: bool) -> WireOperation {
        WireOperation::HoldTransition {
            hold,
            workflow: true,
        }
    }

    /// A link holds the session's background tasks still for its tab's workspace transition
    /// until it lets go, until the move it asks of the session takes over, or until it drops.
    #[test_case(TransitionRelease::Asked ; "asked")]
    #[test_case(TransitionRelease::Moved ; "moved")]
    #[test_case(TransitionRelease::Dropped ; "dropped")]
    fn a_transition_hold_holds_the_sessions_tasks_until_let_go(release: TransitionRelease) {
        smol::block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let tasks = task_runtime(&temp).await;
            let host = Host::serving(false, Some(tasks.clone()), None);
            let link = host.link();
            let mut ledger = OperationLedger::default();
            link.requests
                .send(ledger.begin(holding_transition(true)))
                .expect("the host listens");
            let held = link.replies.recv_async().await.expect("the host replies");
            let refused_while_held = tasks.suspend().is_err();

            match release {
                TransitionRelease::Asked => {
                    link.requests
                        .send(ledger.begin(holding_transition(false)))
                        .expect("the host listens");
                    link.replies.recv_async().await.expect("the host replies");
                }
                TransitionRelease::Moved => {
                    let moving = WireOperation::Transition {
                        transition: WireTransition::Rebind {
                            cwd: PathBuf::from(WORKTREE),
                        },
                    };
                    link.requests
                        .send(ledger.begin(moving))
                        .expect("the host listens");
                    let command = host.command().await;
                    let held_as_moved = tasks.suspend().is_err();
                    let kind = SessionCommandKind::from(&command);
                    host.answer(command);
                    let moved = link.replies.recv_async().await.expect("the host replies");
                    assert_eq!(kind, SessionCommandKind::Transition);
                    assert!(moved.result.is_ok(), "{moved:?}");
                    assert!(held_as_moved, "{MOVE_UNHELD}");
                }
                TransitionRelease::Dropped => {
                    drop(link);
                    host.answer_release().await;
                }
            }
            let let_go = tasks.suspend().is_ok();

            assert_eq!(held.result, Ok(WireOutcome::Done));
            assert!(refused_while_held, "{TRANSITION_UNHELD}");
            assert!(let_go, "{TRANSITION_HOLD_KEPT}");
            tasks.shutdown().await.unwrap();
        });
    }

    /// Holding the session's work for a workspace change moves where its code runs, so only a
    /// link whose policy lets it run shell commands asks it, and the host holds it without the
    /// session. Letting go needs no such link.
    #[test]
    fn a_transition_hold_needs_a_link_that_may_run_shell_commands() {
        smol::block_on(async {
            let capped = refused(&Host::linked(true), holding_transition(true)).await;
            let released = refused(&Host::linked(true), holding_transition(false)).await;
            let uncapped = refused(&Host::new(), holding_transition(true)).await;

            assert_eq!(
                capped,
                Err(WireControlError::Refused {
                    message: format!("{HOLD_TRANSITION} {RUNS_CODE}"),
                })
            );
            assert_eq!(released, Ok(WireOutcome::Done));
            assert_eq!(uncapped, Ok(WireOutcome::Done));
        });
    }

    /// What runs code on the host needs a link whose policy lets it run shell commands, and a
    /// capped link hears the request named.
    #[test_case(workflow(WorkflowRequest::Start(LaunchRequest { name: NAME.into(), args: Value::Null, agent_budget: None })), named(START_WORKFLOW) ; "workflow_start")]
    #[test_case(workflow(WorkflowRequest::Resume { run_id: NAME.into(), agent_budget: None }), named(RESUME_WORKFLOW) ; "workflow_resume")]
    #[test_case(workflow(WorkflowRequest::Trust { name: NAME.into(), digest: DIGEST.into() }), named(TRUST_WORKFLOW) ; "workflow_trust")]
    #[test_case(automation(AutomationRequest::Arm { name: NAME.into(), args: None, origin: ArmOrigin::Manual }), named(ARM_AUTOMATION) ; "automation_arm")]
    #[test_case(automation(AutomationRequest::SetArgs { name: NAME.into(), args: Value::Null }), named(ARM_AUTOMATION) ; "automation_args_arm_again")]
    #[test_case(automation(AutomationRequest::Trust { name: NAME.into(), digest: DIGEST.into() }), named(TRUST_AUTOMATION) ; "automation_trust")]
    #[test_case(autopilot(WireAutopilotRequest::Engage { goal: None }), ENGAGE_AUTOPILOT.into() ; "autopilot_engage")]
    #[test_case(autopilot(WireAutopilotRequest::EngageOwningGoal), ENGAGE_AUTOPILOT.into() ; "autopilot_engage_owning_goal")]
    fn what_runs_code_needs_a_link_that_may_run_shell_commands(
        operation: WireOperation,
        action: String,
    ) {
        smol::block_on(async {
            let capped = refused(&Host::linked(true), operation.clone()).await;
            let mut reached = false;
            requested(&Host::new(), operation, |request| {
                reached = matches!(
                    request,
                    SessionRequest::Workflow { .. }
                        | SessionRequest::Automation { .. }
                        | SessionRequest::Command(SessionCommand::Autopilot { .. })
                );
            })
            .await
            .ok();

            assert_eq!(
                capped,
                Err(WireControlError::Refused {
                    message: format!("{action} {RUNS_CODE}"),
                })
            );
            assert!(reached, "{OTHER_REQUEST}");
        });
    }

    fn mcp(command: WireMcpCommand) -> WireOperation {
        WireOperation::Mcp { command }
    }

    /// An MCP command that starts a server's process on the host needs a link whose policy
    /// lets it run shell commands. Turning a server off or rejecting it starts nothing.
    #[test_case(mcp(WireMcpCommand::Toggle { server: NAME.into(), enabled: true }), Some(named(START_MCP_SERVER)) ; "toggle_on")]
    #[test_case(mcp(WireMcpCommand::Reconnect { server: NAME.into() }), Some(named(START_MCP_SERVER)) ; "reconnect")]
    #[test_case(mcp(WireMcpCommand::TrustOnce { server: NAME.into() }), Some(named(TRUST_MCP_SERVER)) ; "trust_once")]
    #[test_case(mcp(WireMcpCommand::TrustProject { server: NAME.into() }), Some(named(TRUST_MCP_SERVER)) ; "trust_project")]
    #[test_case(mcp(WireMcpCommand::Toggle { server: NAME.into(), enabled: false }), None ; "toggle_off")]
    #[test_case(mcp(WireMcpCommand::Reject { server: NAME.into() }), None ; "reject")]
    fn an_mcp_command_that_starts_a_server_needs_a_link_that_may_run_shell_commands(
        operation: WireOperation,
        action: Option<String>,
    ) {
        smol::block_on(async {
            let reaches = |host: Host, operation: WireOperation| async move {
                let mut reached = false;
                requested(&host, operation, |request| {
                    reached =
                        matches!(request, SessionRequest::Command(SessionCommand::Mcp { .. }));
                })
                .await
                .ok();
                reached
            };
            let capped = match &action {
                Some(_) => Some(refused(&Host::linked(true), operation.clone()).await),
                None => {
                    assert!(
                        reaches(Host::linked(true), operation.clone()).await,
                        "{OTHER_REQUEST}"
                    );
                    None
                }
            };
            let uncapped = reaches(Host::new(), operation).await;

            assert_eq!(
                capped,
                action.map(|action| Err(WireControlError::Refused {
                    message: format!("{action} {RUNS_CODE}"),
                }))
            );
            assert!(uncapped, "{OTHER_REQUEST}");
        });
    }

    fn peer(command: WirePeerCommand) -> WireOperation {
        WireOperation::Peer { command }
    }

    fn reaches_peer(request: SessionRequest) -> Option<PeerCommand> {
        match request {
            SessionRequest::Command(SessionCommand::Peer { command, reply }) => {
                reply.send(Ok(Ok(PeerAnswer::Done)));
                Some(command)
            }
            _ => None,
        }
    }

    /// Letting peers prompt the session unreviewed needs a link whose policy lets it run shell
    /// commands. Holding or refusing their messages, leaving a group, and stopping work need
    /// nothing more.
    #[test_case(peer(WirePeerCommand::SetInbound { policy: InboundPolicy::Auto }), true ; "auto_inbound")]
    #[test_case(peer(WirePeerCommand::SetInbound { policy: InboundPolicy::Accept }), true ; "accept_inbound")]
    #[test_case(peer(WirePeerCommand::SetInbound { policy: InboundPolicy::Hold }), false ; "hold_inbound")]
    #[test_case(peer(WirePeerCommand::SetInbound { policy: InboundPolicy::Refuse }), false ; "refuse_inbound")]
    #[test_case(peer(WirePeerCommand::LeaveGroup { group: NAME.into() }), false ; "leave_group")]
    #[test_case(peer(WirePeerCommand::JoinGroup { group: NAME.into() }), false ; "join_group")]
    #[test_case(peer(WirePeerCommand::CatchUp), false ; "catch_up")]
    #[test_case(peer(WirePeerCommand::ManageWork { work: NAME.into(), action: WireWorkAction::Cancel }), false ; "cancel_work")]
    fn letting_peers_prompt_unreviewed_needs_a_link_that_may_run_shell_commands(
        operation: WireOperation,
        gated: bool,
    ) {
        smol::block_on(async {
            let reaches = |host: Host, operation: WireOperation| async move {
                let mut reached = None;
                requested(&host, operation, |request| reached = reaches_peer(request))
                    .await
                    .ok();
                reached.is_some()
            };
            let capped = match gated {
                true => {
                    let host = Host::linked(true);
                    let leaked = async {
                        host.session
                            .recv_async()
                            .await
                            .expect("the host keeps its control");
                        Err(WireControlError::Refused {
                            message: CODE_RAN.into(),
                        })
                    };
                    Some(future::or(refused(&host, operation.clone()), leaked).await)
                }
                false => {
                    assert!(
                        reaches(Host::linked(true), operation.clone()).await,
                        "{OTHER_REQUEST}"
                    );
                    None
                }
            };
            let uncapped = reaches(Host::new(), operation).await;

            assert_eq!(
                capped,
                gated.then(|| Err(WireControlError::Refused {
                    message: format!("{ADMIT_PEERS_UNREVIEWED} {RUNS_CODE}"),
                }))
            );
            assert!(uncapped, "{OTHER_REQUEST}");
        });
    }

    /// A decision names a review by the id the link kept its token under, and the session
    /// decides on that token. On a link that never kept it the id is stale, and reaches nothing.
    #[test]
    fn a_decision_reaches_the_session_with_the_review_token_the_link_kept() {
        const KEPT_TOKEN: &str = "a decision must carry the token the link kept for its review";
        smol::block_on(async {
            let host = Host::new();
            let token = PeerReviewToken::hosted(NAME.into(), GENERATION);
            let id = host.rpc.reviews.keep(token.clone());
            let other = Host::new();
            let decide = |token| {
                peer(WirePeerCommand::Decide {
                    token,
                    decision: WirePeerDecision::Approve,
                })
            };

            let stale = refused(&other, decide(id)).await;
            let mut reached = None;
            let decided = requested(&host, decide(id), |request| {
                reached = reaches_peer(request);
            })
            .await;

            assert_eq!(
                stale,
                Ok(WireOutcome::Peer {
                    result: Err(STALE_REVIEW.to_owned()),
                })
            );
            assert_eq!(
                decided,
                Ok(WireOutcome::Peer {
                    result: Ok(Box::new(WirePeerAnswer::Done)),
                })
            );
            assert!(
                matches!(
                    reached,
                    Some(PeerCommand::Decide { token: ref decided, decision: PeerDecision::Approve })
                        if *decided == token
                ),
                "{KEPT_TOKEN}: {reached:?}"
            );
        });
    }

    fn permission_answer(answer: WirePermissionAnswer) -> WireOperation {
        WireOperation::PermissionAnswer {
            request_id: TASK.into(),
            answer,
        }
    }

    fn option_for(lifetime: PermissionLifetime) -> WirePermissionAnswer {
        WirePermissionAnswer::AllowOption {
            option_id: NAME.into(),
            lifetime,
        }
    }

    fn composed_for(lifetime: PermissionLifetime) -> WirePermissionAnswer {
        WirePermissionAnswer::AllowComposed {
            rows: vec![
                None,
                Some(WireComposedRow {
                    grant: WireRowGrant::Offered {
                        option_id: NAME.into(),
                    },
                    lifetime,
                }),
            ],
        }
    }

    /// A link whose policy keeps its sessions asking before they run shell commands answers a
    /// permission request only for the call or the conversation, and a denial always: a rule
    /// filed on the host lets code run there unasked.
    #[test_case(WirePermissionAnswer::AllowOnce, false ; "allow_once")]
    #[test_case(WirePermissionAnswer::AllowSession, false ; "allow_session")]
    #[test_case(WirePermissionAnswer::Deny, false ; "deny")]
    #[test_case(WirePermissionAnswer::DenyWithGuidance { guidance: PROMPT.into() }, false ; "deny_with_guidance")]
    #[test_case(option_for(PermissionLifetime::Conversation), false ; "option_for_the_conversation")]
    #[test_case(composed_for(PermissionLifetime::Once), false ; "composed_for_the_call")]
    #[test_case(WirePermissionAnswer::AllowAlwaysLocal, true ; "allow_always_local")]
    #[test_case(WirePermissionAnswer::AllowAlwaysGlobal, true ; "allow_always_global")]
    #[test_case(WirePermissionAnswer::DenyAlwaysLocal, true ; "deny_always_local")]
    #[test_case(WirePermissionAnswer::DenyAlwaysGlobal, true ; "deny_always_global")]
    #[test_case(option_for(PermissionLifetime::Project), true ; "option_for_the_project")]
    #[test_case(composed_for(PermissionLifetime::Global), true ; "composed_for_every_project")]
    fn a_capped_link_files_no_permission_rule(answer: WirePermissionAnswer, files_rule: bool) {
        smol::block_on(async {
            let expected = PermissionAnswer::from(answer.clone());
            let answered = Ok(WireOutcome::Flag { value: true });
            let reached = |request: SessionRequest| {
                let SessionRequest::Command(SessionCommand::PermissionAnswer {
                    answer, reply, ..
                }) = request
                else {
                    panic!("{OTHER_REQUEST}");
                };
                reply.send(Ok(true));
                answer
            };
            let mut capped_reached = None;
            let capped = match files_rule {
                true => refused(&Host::linked(true), permission_answer(answer.clone())).await,
                false => {
                    requested(
                        &Host::linked(true),
                        permission_answer(answer.clone()),
                        |request| capped_reached = Some(reached(request)),
                    )
                    .await
                }
            };
            let mut uncapped_reached = None;
            let uncapped = requested(&Host::new(), permission_answer(answer), |request| {
                uncapped_reached = Some(reached(request));
            })
            .await;

            let expected_capped = match files_rule {
                true => Err(WireControlError::Refused {
                    message: format!("{SAVE_PERMISSION_RULE} {RUNS_CODE}"),
                }),
                false => answered.clone(),
            };
            assert_eq!(capped, expected_capped);
            assert_eq!(capped_reached, (!files_rule).then(|| expected.clone()));
            assert_eq!(uncapped, answered);
            assert_eq!(uncapped_reached, Some(expected));
        });
    }

    #[test]
    fn no_controller_shuts_the_hosts_workflow_runtime_down() {
        smol::block_on(async {
            let result = refused(&Host::new(), workflow(WorkflowRequest::Shutdown)).await;

            assert_eq!(
                result,
                Err(WireControlError::Refused {
                    message: HOST_SHUTS_WORKFLOWS.into(),
                })
            );
        });
    }

    /// R-V1AMEND: a native client mirrors the question form, so it asks about it as the host's
    /// own front end does.
    #[test]
    fn a_clarification_reaches_the_session_with_its_form_and_asker() {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            link.requests
                .send(ledger.begin(WireOperation::AsideStart {
                    task_id: None,
                    kind: WireAsideKind::Clarify {
                        context: FORM.into(),
                    },
                    header: CONTROLLER_LABEL.into(),
                    prompt: prompt(),
                }))
                .expect("the host listens");

            let SessionCommand::Aside(AsideRequest::Start {
                prompt: AsidePrompt::Clarify { ask, context },
                controller,
                reply,
                ..
            }) = host.command().await
            else {
                panic!("{OTHER_REQUEST}");
            };
            reply.send(Ok(AsideAdmission::Busy));

            assert_eq!(
                (ask.question.text.as_str(), context.as_str()),
                (PROMPT, FORM)
            );
            assert_eq!(controller.as_ref(), Some(&host.controller));
            assert!(
                link.replies
                    .recv_async()
                    .await
                    .expect("the host replies")
                    .result
                    .is_ok()
            );
        });
    }

    #[test]
    fn a_changed_prefix_reaches_the_session_as_the_run_command() {
        smol::block_on(async {
            let host = Host::new();
            let link = host.link();
            let mut ledger = OperationLedger::default();
            link.requests
                .send(ledger.begin(WireOperation::Run {
                    command: WireAgentCommand::PrefixChanged,
                }))
                .expect("the host listens");

            let command = host.command().await;

            assert!(
                matches!(
                    command,
                    SessionCommand::Run {
                        command: AgentCommand::PrefixChanged,
                        ..
                    }
                ),
                "{OTHER_REQUEST}"
            );
        });
    }

    /// A change of the guidance waiting for a task, as a link asks for it and as the host's own
    /// tab makes it on the registry.
    #[derive(Clone, Copy, Debug)]
    enum GuidanceChange {
        Remove,
        BeginEdit,
        FinishEdit,
        CancelEdit,
        Move,
        Promote,
        Delivery,
    }

    impl GuidanceChange {
        fn ask(self, id: QueueItemId) -> TaskAsk {
            match self {
                Self::Remove => TaskAsk::Remove(id),
                Self::BeginEdit => TaskAsk::BeginEdit(id),
                Self::FinishEdit => TaskAsk::FinishEdit {
                    id,
                    draft: EDITED_GUIDANCE.into(),
                },
                Self::CancelEdit => TaskAsk::CancelEdit(id),
                Self::Move => TaskAsk::Move { id, up: false },
                Self::Promote => TaskAsk::Promote(id),
                Self::Delivery => TaskAsk::Delivery(QueueDelivery::TogetherNextTurn),
            }
        }

        fn apply(self, registry: &TaskGuidance, id: QueueItemId) {
            let applied = match self {
                Self::Remove => registry.remove(GUIDED_TASK, id, None).map(drop),
                Self::BeginEdit => registry
                    .begin_edit(GUIDED_TASK, id)
                    .map(drop)
                    .map_err(Into::into),
                Self::FinishEdit => registry
                    .finish_edit(GUIDED_TASK, id, EDITED_GUIDANCE.into())
                    .map_err(Into::into),
                Self::CancelEdit => registry.cancel_edit(GUIDED_TASK, id).map_err(Into::into),
                Self::Move => registry.move_item(GUIDED_TASK, id, false, None),
                Self::Promote => registry.promote(GUIDED_TASK, id, None).map(drop),
                Self::Delivery => registry
                    .toggle_delivery(GUIDED_TASK)
                    .map(drop)
                    .map_err(Into::into),
            };
            applied.expect(GUIDANCE_HELD);
        }

        fn edits_first(self) -> bool {
            matches!(self, Self::FinishEdit | Self::CancelEdit)
        }

        fn applied(self, id: QueueItemId) -> WireOutcome {
            match self {
                Self::Remove => WireOutcome::QueueRemoved {
                    removed: Some(WireQueueRemoval {
                        id,
                        message_id: None,
                    }),
                },
                Self::BeginEdit => WireOutcome::QueueDraft {
                    draft: Some(WireDraft {
                        text: FIRST_GUIDANCE.into(),
                        images: Vec::new(),
                        paste_ranges: Vec::new(),
                    }),
                },
                Self::Delivery => WireOutcome::Done,
                Self::FinishEdit | Self::CancelEdit | Self::Move | Self::Promote => {
                    WireOutcome::Flag { value: true }
                }
            }
        }

        fn refused(self) -> WireOutcome {
            match self {
                Self::Remove => WireOutcome::QueueRemoved { removed: None },
                Self::BeginEdit => WireOutcome::QueueDraft { draft: None },
                _ => WireOutcome::Flag { value: false },
            }
        }
    }

    /// A registry holding [`GUIDED_TASK`], whose queue the returned reader keeps read, with the
    /// user's [`FIRST_GUIDANCE`] and [`SECOND_GUIDANCE`], then the agent's, waiting.
    fn guided() -> (TaskGuidance, SteeringQueueReceiver, [QueueItemId; 3]) {
        let registry = TaskGuidance::new(GuidanceEnd::Withdraw);
        let (_, reader) = hold_task(&registry, GUIDED_TASK);
        let sent = |text: &str, from_agent: bool| {
            let input = guidance_input(text);
            let sent = if from_agent {
                registry.guide_as_agent(GUIDED_TASK, input, false)
            } else {
                registry.guide(GUIDED_TASK, input, false, None)
            };
            sent.expect(GUIDANCE_HELD).id
        };
        let ids = [
            sent(FIRST_GUIDANCE, false),
            sent(SECOND_GUIDANCE, false),
            sent(AGENTS_GUIDANCE, true),
        ];
        (registry, reader, ids)
    }

    /// What `registry` lists waiting for [`GUIDED_TASK`], leaving out the ids.
    fn guidance_shown(
        registry: &TaskGuidance,
    ) -> (Vec<(String, PromptAdmission, bool)>, QueueDelivery) {
        let listing = registry.listing(GUIDED_TASK).expect(GUIDANCE_HELD);
        (
            listing
                .items
                .into_iter()
                .map(|item| (item.text, item.admission, item.editing))
                .collect(),
            listing.delivery,
        )
    }

    /// Has a link ask `host` for `change` of the guidance `id` names, answering the result the
    /// link got without the session hearing of it.
    fn asked(host: &Host, change: GuidanceChange, id: QueueItemId) -> WireResult {
        smol::block_on(async {
            let link = host.link();
            let mut ledger = OperationLedger::default();
            let request = ledger.begin(task_operation(GUIDED_TASK.into(), change.ask(id)));
            link.requests
                .send(request.clone())
                .expect("the host listens");
            let reply = link.replies.recv_async().await.expect("the host replies");
            assert!(host.session.is_empty(), "{TASK_CHANGE_REACHED_SESSION}");
            match ledger.settle(reply) {
                Some(Settled::Answered { op, result }) if op == request.op => result,
                settled => panic!("the reply settled {settled:?}, not {:?}", request.op),
            }
        })
    }

    #[test_case(GuidanceChange::Remove ; "remove")]
    #[test_case(GuidanceChange::BeginEdit ; "begin_edit")]
    #[test_case(GuidanceChange::FinishEdit ; "finish_edit")]
    #[test_case(GuidanceChange::CancelEdit ; "cancel_edit")]
    #[test_case(GuidanceChange::Move ; "move")]
    #[test_case(GuidanceChange::Promote ; "promote")]
    #[test_case(GuidanceChange::Delivery ; "delivery")]
    fn a_task_queue_operation_reaches_the_registry(change: GuidanceChange) {
        let (registry, _reader, [first, ..]) = guided();
        let (in_process, _in_process_reader, [in_process_first, ..]) = guided();
        if change.edits_first() {
            GuidanceChange::BeginEdit.apply(&registry, first);
            GuidanceChange::BeginEdit.apply(&in_process, in_process_first);
        }
        change.apply(&in_process, in_process_first);
        let host = Host::serving(false, None, Some(registry.clone()));

        let result = asked(&host, change, first);

        assert_eq!(result, Ok(change.applied(first)));
        assert_eq!(
            guidance_shown(&registry),
            guidance_shown(&in_process),
            "{UNLIKE_IN_PROCESS}"
        );
    }

    #[test_case(GuidanceChange::Remove, true ; "remove")]
    #[test_case(GuidanceChange::BeginEdit, true ; "begin_edit")]
    #[test_case(GuidanceChange::FinishEdit, true ; "finish_edit")]
    #[test_case(GuidanceChange::CancelEdit, true ; "cancel_edit")]
    #[test_case(GuidanceChange::Promote, true ; "promote")]
    #[test_case(GuidanceChange::Move, true ; "move")]
    #[test_case(GuidanceChange::Remove, false ; "without_task_guidance")]
    #[test_case(GuidanceChange::Delivery, false ; "delivery_without_task_guidance")]
    fn a_task_operation_naming_agent_guidance_is_refused(change: GuidanceChange, held: bool) {
        let (registry, _reader, [.., agents]) = guided();
        let before = guidance_shown(&registry);
        let host = Host::serving(false, None, held.then(|| registry.clone()));

        let result = asked(&host, change, agents);

        assert_eq!(result, Ok(change.refused()), "{AGENT_GUIDANCE_CHANGED}");
        assert_eq!(
            guidance_shown(&registry),
            before,
            "{AGENT_GUIDANCE_CHANGED}"
        );
    }
}
