//! A remote tab's control of the session its host runs. Each command a front end asks of the
//! session goes to the host as the operation it is on the wire, the host resolves its intent,
//! and the answer comes back as the session's own. A command whose channel ended before the
//! host answered ends with its outcome unknown, and nothing ever sends it again.

use std::sync::Arc;

use arc_swap::ArcSwap;
use caudra_agent::context::ContextKey;
use caudra_agent::native::{CopiedQueue, Project, QueueAsk, TaskAsk, WirePeerCommand};
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::control::{
    AgentCommand, AsidePrompt, AsideRequest, AutomationControl, AutomationFuture, AutopilotReceipt,
    AutopilotRequest, CancelTarget, ControlCapabilities, ControlError, ControlReply,
    ControllerHold, ForkDraft, GoalRequest, HoldChange, HostFork, HostForking, HostImplemented,
    HostImplementing, LiveCommand, ModeModel, ModeSelected, PlanImplementation, QueueAdmission,
    QueueListing, QueueOutcome, QueuePrompt, QueueRequest, QueueWithdrawal, QueuedMessage,
    Restored, RunControl, SessionCommand, SessionControl, SessionModel, SessionRequest,
    TaskControl, TaskFuture, TaskGuideReceipt, TaskOperation, TaskTarget, Transition,
    TransitionReceipt, UnsupportedControl, VacateHook, VacateRequest, WorkflowControl,
    WorkflowFuture, WorkspaceRebindTarget,
};
use caudra_agent::session::query::SessionQuery;
use caudra_agent::session::{ModelSlot, SessionEvents};
use caudra_agent::{AgentInput, McpCommand, PromptAdmission, QueueDelivery, TaskCard};
use caudra_automation::request::{AutomationRequest, SessionSignal};
use caudra_automation::snapshot::PauseSource;
use caudra_workflow::WorkflowRequest;

use super::answers::{query_answer, thinking_config, unexpected};
use super::client::{Asking, Requests, flush_asks};
use super::rpc::{
    WireAgentCommand, WireAsideKind, WireAutomationSignal, WireAutopilotRequest, WireClientSpend,
    WireDocument, WireDraft, WireHold, WireImplementOpening, WireMcpCommand, WireOperation,
    WireOutcome, WirePrompt, WireQuery, WireTransition,
};

/// Why a fork asked for as one this process runs is refused, before the session it became:
/// the host forked it and runs the fork, which only [`SessionControl::fork_on_host`] opens.
pub const FORKED_ON_HOST: &str = "The host forked the session into";

/// What a remote tab asks of the session its host runs, across the channel `requests` writes
/// to. Its queue reads come from the host's last listing in `queue`, or before the first from
/// the session's copy, `events`, and the prefixes it reads show on `shown`, the tab's own model.
/// A removal asking the session to leave its worktree goes to the tab's `vacate_hook`, as it does
/// for a session the tab runs, and the tab holds the session's runs on the host while it decides.
pub struct RemoteControl {
    requests: Arc<Requests>,
    events: SessionEvents,
    queue: CopiedQueue,
    shown: Arc<ArcSwap<ModelSlot>>,
    vacate_hook: Option<Arc<dyn VacateHook>>,
}

impl RemoteControl {
    pub(super) fn new(
        requests: Arc<Requests>,
        events: SessionEvents,
        queue: CopiedQueue,
        shown: Arc<ArcSwap<ModelSlot>>,
        vacate_hook: Option<Arc<dyn VacateHook>>,
    ) -> Self {
        Self {
            requests,
            events,
            queue,
            shown,
            vacate_hook,
        }
    }

    /// Sends `operation` behind every queue edit the tab made before, so the host never takes
    /// it up first: a cancel never lets a prompt start that the tab dropped before it.
    fn submit(&self, operation: WireOperation) -> Result<Asking, ControlError> {
        flush_asks(&self.queue, &self.requests);
        self.requests.submit(operation)
    }

    /// Sends `operation` now, then answers `reply` with what `answer` makes of the host's
    /// outcome once it comes.
    fn ask<T: Send + 'static>(
        &self,
        operation: Result<WireOperation, ControlError>,
        reply: ControlReply<T>,
        answer: impl FnOnce(WireOutcome) -> Result<T, ControlError> + Send + 'static,
    ) -> Result<(), ControlError> {
        let asking = match operation {
            Ok(operation) => self.submit(operation)?,
            Err(refused) => {
                reply.send(Err(refused));
                return Ok(());
            }
        };
        smol::spawn(answered(asking, reply, answer)).detach();
        Ok(())
    }

    fn command(&self, command: SessionCommand) -> Result<(), ControlError> {
        use WireOperation as Op;
        match command {
            SessionCommand::SetModel { spec, reply } => {
                self.ask(Ok(Op::SetModel { spec }), reply, |outcome| match outcome {
                    WireOutcome::Model { model } => model.try_into(),
                    outcome => unexpected(outcome),
                })
            }
            SessionCommand::SetMode {
                mode,
                plan,
                model,
                reply,
            } => self.ask(
                Ok(Op::SetMode {
                    mode,
                    kept: model == ModeModel::Kept,
                    plan,
                }),
                reply,
                ModeSelected::try_from,
            ),
            SessionCommand::SetThinking { thinking, reply } => self.ask(
                Ok(Op::SetThinking { thinking }),
                reply,
                |outcome| match outcome {
                    WireOutcome::Thinking { thinking } => thinking_config(&thinking),
                    outcome => unexpected(outcome),
                },
            ),
            SessionCommand::SetFast { fast, reply } => {
                self.ask(Ok(Op::SetFast { fast }), reply, done)
            }
            SessionCommand::Rewind { message, reply } => {
                self.ask(Ok(Op::Rewind { message }), reply, restored)
            }
            SessionCommand::Revert { at, mode, reply } => self.ask(
                Ok(Op::Revert {
                    at,
                    mode: mode.into(),
                }),
                reply,
                restored,
            ),
            SessionCommand::Unrevert { reply } => self.ask(Ok(Op::Unrevert), reply, restored),
            SessionCommand::Fork {
                at,
                into: None,
                reply,
            } => self.ask(Ok(Op::Fork { at }), reply, |outcome| match outcome {
                WireOutcome::Forked { session, .. } => {
                    Err(ControlError::Failed(format!("{FORKED_ON_HOST} {session}")))
                }
                outcome => unexpected(outcome),
            }),
            SessionCommand::Transition { transition, reply } => self.ask(
                wire_transition(transition).map(|transition| Op::Transition { transition }),
                reply,
                |outcome| match outcome {
                    WireOutcome::Transitioned {
                        boundary_run_id,
                        rewrite_generation,
                    } => Ok(TransitionReceipt {
                        boundary_run_id,
                        rewrite_generation,
                    }),
                    outcome => unexpected(outcome),
                },
            ),
            SessionCommand::Aside(request) => self.aside(request),
            SessionCommand::Goal(request) => self.goal(request),
            SessionCommand::Autopilot { request, reply } => self.ask(
                Ok(Op::Autopilot {
                    request: wire_autopilot(request),
                }),
                reply,
                |outcome| match outcome {
                    WireOutcome::Autopilot { engaged, goal } => Ok(AutopilotReceipt {
                        engaged,
                        goal: goal.map(Into::into),
                    }),
                    outcome => unexpected(outcome),
                },
            ),
            SessionCommand::Queue(request) => self.queue(request),
            SessionCommand::GuideTask {
                task_id,
                message,
                interrupt,
                reply,
            } => self.ask(
                Ok(Op::GuideTask {
                    task_id,
                    prompt: queued_prompt(message),
                    interrupt,
                }),
                reply,
                TaskGuideReceipt::try_from,
            ),
            SessionCommand::RunLearner { reply } => self.ask(Ok(Op::RunLearner), reply, flag),
            SessionCommand::Conversation {
                task_id,
                command: LiveCommand::RetryNow,
                reply,
            } => self.ask(Ok(Op::RetryNow { task_id }), reply, done),
            SessionCommand::Conversation {
                task_id,
                command: LiveCommand::Switch(change),
                reply,
            } => self.ask(
                Ok(Op::SwitchConversation {
                    task_id,
                    model: change.route.map(|(_, model)| model.spec()),
                    thinking: change.thinking.map(|thinking| thinking.to_string()),
                }),
                reply,
                done,
            ),
            SessionCommand::SwitchConversation {
                task_id,
                model,
                thinking,
                reply,
            } => self.ask(
                Ok(Op::SwitchConversation {
                    task_id,
                    model,
                    thinking,
                }),
                reply,
                done,
            ),
            SessionCommand::SwitchTask {
                task_id,
                change,
                reply,
            } => self.ask(
                Ok(Op::SwitchTask {
                    task_id,
                    model: change.route.map(|(_, model)| model.spec()),
                    thinking: change.thinking.map(|thinking| thinking.to_string()),
                }),
                reply,
                |outcome| match outcome {
                    WireOutcome::TaskSwitched { switched } => Ok(switched.into()),
                    outcome => unexpected(outcome),
                },
            ),
            SessionCommand::SendInput { input, reply } => self.ask(
                Ok(Op::QueueSubmit {
                    prompt: input_prompt(&input),
                    admission: PromptAdmission::Queue,
                    plan_choice: None,
                    displayed: false,
                }),
                reply,
                |outcome| match QueueAdmission::try_from(outcome)?.outcome {
                    QueueOutcome::Refused(refusal) => {
                        Err(ControlError::Failed(format!("{refusal:?}")))
                    }
                    _ => Ok(()),
                },
            ),
            SessionCommand::Compact { reply } => self.ask(Ok(Op::Compact), reply, done),
            SessionCommand::Run { command, reply } => self.ask(
                Ok(Op::Run {
                    command: wire_command(command),
                }),
                reply,
                done,
            ),
            SessionCommand::CancelRun { target, reply } => self.ask(
                Ok(Op::CancelRun {
                    run_id: match target {
                        CancelTarget::Current => None,
                        CancelTarget::Run(run_id) => Some(run_id),
                    },
                }),
                reply,
                |outcome| match outcome {
                    WireOutcome::Cancel { outcome } => Ok(outcome.into()),
                    outcome => unexpected(outcome),
                },
            ),
            SessionCommand::SetTitle { title, reply } => {
                self.ask(Ok(Op::SetTitle { title }), reply, done)
            }
            SessionCommand::Answer {
                request_id,
                payload,
                reply,
                ..
            } => self.ask(
                Ok(Op::Answer {
                    request_id,
                    payload,
                }),
                reply,
                flag,
            ),
            SessionCommand::PermissionAnswer {
                request_id,
                answer,
                reply,
                ..
            } => self.ask(
                Ok(Op::PermissionAnswer {
                    request_id,
                    answer: answer.into(),
                }),
                reply,
                flag,
            ),
            SessionCommand::ReloadSettings { reply, .. } => {
                self.ask(Ok(Op::ReloadSettings), reply, done)
            }
            SessionCommand::CommitSelection { selection, reply } => {
                let SessionModel {
                    model,
                    thinking,
                    fast,
                } = *selection;
                self.ask(
                    Ok(Op::CommitSelection {
                        spec: model.spec(),
                        thinking: thinking.to_string(),
                        fast,
                    }),
                    reply,
                    done,
                )
            }
            SessionCommand::Mcp { command, reply } => self.ask(
                wire_mcp(command).map(|command| Op::Mcp { command }),
                reply,
                done,
            ),
            SessionCommand::Peer { command, reply } => match WirePeerCommand::of(command) {
                Ok(command) => self.ask(Ok(Op::Peer { command }), reply, |outcome| match outcome {
                    WireOutcome::Peer { result } => {
                        Ok(result.and_then(|answer| answer.command_answer()))
                    }
                    outcome => unexpected(outcome),
                }),
                Err(stale) => {
                    reply.send(Ok(Err(stale)));
                    Ok(())
                }
            },
            SessionCommand::AutomationSignal { signal, reply } => self.ask(
                wire_signal(signal).map(|signal| Op::AutomationSignal { signal }),
                reply,
                done,
            ),
            SessionCommand::ClientSpend(spend) => {
                let caudra_agent::session::control::ClientSpend {
                    provider,
                    account,
                    model,
                    usage,
                    cost,
                    billing,
                    purpose: _,
                } = *spend;
                self.requests
                    .submit(Op::ClientSpend {
                        spend: WireClientSpend {
                            provider,
                            account,
                            model,
                            usage,
                            cost,
                            billing,
                        },
                    })
                    .map(drop)
            }
            SessionCommand::SetPrivate { private, reply } => {
                self.ask(Ok(Op::SetPrivate { private }), reply, done)
            }
            SessionCommand::Query { query, reply } => {
                let shown = Arc::clone(&self.shown);
                self.ask(
                    Ok(Op::Query {
                        query: wire_query(query),
                    }),
                    reply,
                    move |outcome| query_answer(outcome, &shown.load()),
                )
            }
            SessionCommand::Vacate {
                root,
                destination,
                deadline,
                leave,
                reply,
            } => {
                let request = VacateRequest {
                    root,
                    destination,
                    deadline,
                    leave,
                    reply,
                };
                match &self.vacate_hook {
                    Some(hook) => hook.vacate(request),
                    None => request
                        .reply
                        .send(Err(ControlError::Unsupported(UnsupportedControl::Vacate))),
                }
                Ok(())
            }
            SessionCommand::HoldForRemoval { worktree, reply } => {
                self.ask(Ok(Op::Vacate { worktree }), reply, flag)
            }
            SessionCommand::HoldTransition {
                hold,
                workflow,
                reply,
            } => self.ask(Ok(Op::HoldTransition { hold, workflow }), reply, done),
            command @ (SessionCommand::Fork { .. }
            | SessionCommand::SaveClientState { .. }
            | SessionCommand::AdoptSelection { .. }) => {
                let capability = command.capability();
                command.reject(ControlError::Unsupported(capability));
                Ok(())
            }
        }
    }

    fn aside(&self, request: AsideRequest) -> Result<(), ControlError> {
        use WireOperation as Op;
        match request {
            AsideRequest::Start {
                task_id,
                prompt,
                reply,
                ..
            } => {
                let (kind, ask) = match prompt {
                    AsidePrompt::Question(ask) => (WireAsideKind::Question, ask),
                    AsidePrompt::NewThread(ask) => (WireAsideKind::NewThread, ask),
                    AsidePrompt::CatchUp(ask) => (WireAsideKind::CatchUp, ask),
                    AsidePrompt::Clarify { ask, context } => {
                        (WireAsideKind::Clarify { context }, ask)
                    }
                };
                let question = ask.question;
                let prompt = WirePrompt {
                    text: question.text,
                    message_id: None,
                    images: inlined(&question.images),
                    documents: Vec::new(),
                    mentions: question.mentions,
                    commits: question.commits,
                    paste_ranges: Vec::new(),
                    plan: None,
                    preamble: Vec::new(),
                    prompt: None,
                };
                self.ask(
                    Ok(Op::AsideStart {
                        task_id,
                        kind,
                        header: ask.header,
                        prompt,
                    }),
                    reply,
                    |outcome| match outcome {
                        WireOutcome::Aside { admission } => Ok(admission.into()),
                        outcome => unexpected(outcome),
                    },
                )
            }
            AsideRequest::Stop { run_id, reply } => {
                self.ask(Ok(Op::AsideStop { run_id }), reply, flag)
            }
            AsideRequest::Forget {
                task_id,
                clarifying,
                reply,
            } => self.ask(
                Ok(Op::AsideForget {
                    task_id,
                    clarifying,
                }),
                reply,
                flag,
            ),
        }
    }

    fn goal(&self, request: GoalRequest) -> Result<(), ControlError> {
        use WireOperation as Op;
        match request {
            GoalRequest::Set { condition, reply } => self.ask(
                Ok(Op::GoalSet { condition }),
                reply,
                |outcome| match outcome {
                    WireOutcome::Goal { admission } => Ok(admission.into()),
                    outcome => unexpected(outcome),
                },
            ),
            GoalRequest::Clear { reply } => {
                self.ask(Ok(Op::GoalClear), reply, |outcome| match outcome {
                    WireOutcome::GoalCleared { condition } => Ok(condition),
                    outcome => unexpected(outcome),
                })
            }
            GoalRequest::SetContinuationLimit { limit, reply } => {
                self.ask(Ok(Op::GoalLimit { limit }), reply, done)
            }
            request @ GoalRequest::Announce { .. } => {
                request.reject(ControlError::Unsupported(UnsupportedControl::GoalState));
                Ok(())
            }
        }
    }

    fn queue(&self, request: QueueRequest) -> Result<(), ControlError> {
        use WireOperation as Op;
        match request {
            QueueRequest::List { reply } => {
                reply.send(Ok(listing(&self.queue, &self.events)));
                Ok(())
            }
            QueueRequest::WithdrawController { reply, .. } => {
                self.ask(Ok(Op::QueueWithdraw), reply, QueueWithdrawal::try_from)
            }
            QueueRequest::Submit {
                prompt,
                admission,
                plan_choice,
                reply,
                ..
            } => self.ask(
                Ok(Op::QueueSubmit {
                    displayed: matches!(prompt, QueuePrompt::Shown(_)),
                    prompt: queue_prompt(prompt),
                    admission,
                    plan_choice,
                }),
                reply,
                QueueAdmission::try_from,
            ),
            QueueRequest::Compact {
                message_id, reply, ..
            } => self.ask(
                Ok(Op::QueueCompact { message_id }),
                reply,
                QueueAdmission::try_from,
            ),
            QueueRequest::Edit {
                id,
                expected_revision,
                input,
                reply,
            } => self.ask(
                Ok(Op::QueueEdit {
                    id,
                    expected_revision,
                    prompt: input_prompt(&input),
                }),
                reply,
                flag,
            ),
            QueueRequest::BeginEdit {
                id,
                expected_revision,
                reply,
            } => self.ask(
                Ok(Op::QueueBeginEdit {
                    id,
                    expected_revision,
                    task_id: None,
                }),
                reply,
                |outcome| match outcome {
                    WireOutcome::QueueDraft { draft } => Ok(draft.map(Into::into)),
                    outcome => unexpected(outcome),
                },
            ),
            QueueRequest::FinishEdit {
                id,
                expected_revision,
                message,
                reply,
            } => self.ask(
                Ok(Op::QueueFinishEdit {
                    id,
                    expected_revision,
                    prompt: queued_prompt(message),
                    task_id: None,
                }),
                reply,
                flag,
            ),
            QueueRequest::CancelEdit {
                id,
                expected_revision,
                reply,
            } => self.ask(
                Ok(Op::QueueCancelEdit {
                    id,
                    expected_revision,
                    task_id: None,
                }),
                reply,
                flag,
            ),
            QueueRequest::Move {
                id,
                expected_revision,
                up,
                reply,
            } => self.ask(
                Ok(Op::QueueMove {
                    id,
                    expected_revision,
                    up,
                    task_id: None,
                }),
                reply,
                flag,
            ),
            QueueRequest::Remove {
                id,
                expected_revision,
                reply,
            } => self.ask(
                Ok(Op::QueueRemove {
                    id,
                    expected_revision,
                    task_id: None,
                }),
                reply,
                |outcome| match outcome {
                    WireOutcome::QueueRemoved { removed } => Ok(removed.map(Into::into)),
                    outcome => unexpected(outcome),
                },
            ),
            QueueRequest::SetAdmission {
                id,
                expected_revision,
                admission,
                reply,
            } => self.ask(
                Ok(Op::QueueSetAdmission {
                    id,
                    expected_revision,
                    admission,
                    task_id: None,
                }),
                reply,
                flag,
            ),
            QueueRequest::Pause { paused, reply } => {
                self.ask(Ok(Op::QueuePause { paused }), reply, done)
            }
            QueueRequest::SetDelivery {
                delivery,
                expected_revision,
                reply,
            } => self.ask(
                Ok(Op::QueueSetDelivery {
                    together: delivery == QueueDelivery::TogetherNextTurn,
                    expected_revision,
                    task_id: None,
                }),
                reply,
                done,
            ),
            QueueRequest::Hold {
                id,
                expected_revision,
                reply,
            } => self.ask(
                Ok(Op::QueueHold {
                    id,
                    expected_revision,
                }),
                reply,
                flag,
            ),
            QueueRequest::ControllerHold {
                change: HoldChange::Set(hold),
                reply,
                ..
            } => self.ask(
                Ok(Op::ControllerHold {
                    hold: wire_hold(hold),
                }),
                reply,
                flag,
            ),
            request @ QueueRequest::ControllerHold {
                change: HoldChange::Release,
                ..
            } => {
                request.reject(ControlError::Unsupported(UnsupportedControl::Queue));
                Ok(())
            }
            request @ (QueueRequest::Place { .. }
            | QueueRequest::Release { .. }
            | QueueRequest::Get { .. }) => {
                request.reject(ControlError::Unsupported(UnsupportedControl::QueuedPrompts));
                Ok(())
            }
        }
    }
}

/// Answers `reply` with what `answer` makes of the outcome `asking` comes to.
async fn answered<T>(
    asking: Asking,
    reply: ControlReply<T>,
    answer: impl FnOnce(WireOutcome) -> Result<T, ControlError>,
) {
    reply.send(asking.outcome().await.and_then(answer));
}

/// Every control a remote tab asks of its host but what only the host's own front end does, a
/// Plan choice, which a host from before it drops without a word, and a removal's request to
/// leave unless the tab `vacates` itself.
fn remote_capabilities(vacates: bool) -> ControlCapabilities {
    ControlCapabilities::matching(move |capability| match capability {
        UnsupportedControl::Vacate => vacates,
        UnsupportedControl::ClientState
        | UnsupportedControl::ResetHistory
        | UnsupportedControl::QueuedPrompts
        | UnsupportedControl::PlanChoice => false,
        _ => true,
    })
}

impl SessionControl for RemoteControl {
    fn capabilities(&self) -> ControlCapabilities {
        remote_capabilities(self.vacate_hook.is_some())
    }

    fn fork_on_host(&self, at: Option<HistoryAnchor>) -> Option<HostForking> {
        let asking = self.submit(WireOperation::Fork { at });
        Some(Box::pin(async move {
            match asking?.outcome().await? {
                WireOutcome::Forked {
                    session,
                    draft,
                    warning,
                } => Ok(HostFork {
                    session,
                    draft: draft.map(|WireDraft { text, images, .. }| ForkDraft { text, images }),
                    warning,
                }),
                outcome => unexpected(outcome),
            }
        }))
    }

    fn implement_on_host(&self, plan: PlanImplementation) -> Option<HostImplementing> {
        let PlanImplementation {
            target,
            content,
            header,
        } = plan;
        let asking = self.submit(WireOperation::ClearAndImplement {
            target,
            content,
            header,
        });
        Some(Box::pin(async move {
            match asking?.outcome().await? {
                WireOutcome::Implemented { session, warning } => {
                    Ok(HostImplemented { session, warning })
                }
                outcome => unexpected(outcome),
            }
        }))
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        let capability = request.capability();
        if !self.capabilities().supports(&capability) {
            request.reject(ControlError::Unsupported(capability));
            return Ok(());
        }
        match request {
            SessionRequest::Command(command) => self.command(command),
            SessionRequest::Task {
                target,
                operation,
                reply,
            } => self.ask(
                Ok(WireOperation::Task {
                    target: target.into(),
                    operation: operation.into(),
                }),
                reply,
                task_card,
            ),
            SessionRequest::ShellStop {
                execution_id,
                reply,
            } => self.ask(Ok(WireOperation::ShellStop { execution_id }), reply, done),
            SessionRequest::ResumeInterrupted { reply } => {
                self.ask(Ok(WireOperation::ResumeInterrupted), reply, done)
            }
            SessionRequest::Workflow { request, reply } => self.ask(
                Ok(WireOperation::Workflow { request }),
                reply,
                |outcome| match outcome {
                    WireOutcome::Workflow { result } => result.map_err(Into::into),
                    outcome => unexpected(outcome),
                },
            ),
            SessionRequest::Automation { request, reply } => self.ask(
                Ok(WireOperation::Automation { request }),
                reply,
                |outcome| match outcome {
                    WireOutcome::Automation { result } => result.map_err(Into::into),
                    outcome => unexpected(outcome),
                },
            ),
        }
    }
}

impl RunControl for RemoteControl {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.submit(WireOperation::Run {
            command: wire_command(command),
        })
        .map(drop)
    }
}

impl TaskControl for RemoteControl {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        let asking = self.submit(WireOperation::Task {
            target: target.into(),
            operation: operation.into(),
        });
        Box::pin(async move { task_card(asking?.outcome().await?) })
    }
}

impl WorkflowControl for RemoteControl {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        let asking = self.submit(WireOperation::Workflow { request });
        Box::pin(async move {
            match asking?.outcome().await? {
                WireOutcome::Workflow { result } => result,
                outcome => unexpected(outcome).map_err(Into::into),
            }
        })
    }
}

impl AutomationControl for RemoteControl {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        let asking = self.submit(WireOperation::Automation { request });
        Box::pin(async move {
            match asking?.outcome().await? {
                WireOutcome::Automation { result } => result,
                outcome => unexpected(outcome).map_err(Into::into),
            }
        })
    }

    fn automation_signal(&self, signal: SessionSignal) {
        if let Ok(signal) = wire_signal(signal) {
            let _ = self.submit(WireOperation::AutomationSignal { signal });
        }
    }
}

pub(super) fn task_card(outcome: WireOutcome) -> Result<TaskCard, ControlError> {
    match outcome {
        WireOutcome::Task { card } => Ok(*card),
        outcome => unexpected(outcome),
    }
}

fn done(outcome: WireOutcome) -> Result<(), ControlError> {
    match outcome {
        WireOutcome::Done => Ok(()),
        outcome => unexpected(outcome),
    }
}

fn flag(outcome: WireOutcome) -> Result<bool, ControlError> {
    match outcome {
        WireOutcome::Flag { value } => Ok(value),
        outcome => unexpected(outcome),
    }
}

fn restored(outcome: WireOutcome) -> Result<Restored, ControlError> {
    match outcome {
        WireOutcome::Restored(restored) => Ok((*restored).into()),
        outcome => unexpected(outcome),
    }
}

/// The move `transition` names as the host resolves it. A restore is the host's own front
/// end's, and a remote workspace's move goes by the path its user named.
fn wire_transition(transition: Transition) -> Result<WireTransition, ControlError> {
    match transition {
        Transition::Profile { name, .. } => Ok(WireTransition::Profile { name }),
        Transition::Rebind(target) | Transition::HeldRebind { target, .. } => {
            Ok(WireTransition::Rebind {
                cwd: match *target {
                    WorkspaceRebindTarget::Local { cwd, .. } => cwd,
                    WorkspaceRebindTarget::Remote { change, .. } => change.display_path.into(),
                },
            })
        }
        transition @ Transition::Restore { .. } => {
            Err(ControlError::Unsupported(transition.capability()))
        }
    }
}

fn wire_autopilot(request: AutopilotRequest) -> WireAutopilotRequest {
    match request {
        AutopilotRequest::Engage { goal } => WireAutopilotRequest::Engage { goal },
        AutopilotRequest::EngageOwningGoal => WireAutopilotRequest::EngageOwningGoal,
        AutopilotRequest::Stop { by } => WireAutopilotRequest::Stop { by },
        AutopilotRequest::Settle { seq, outcome } => WireAutopilotRequest::Settle { seq, outcome },
    }
}

fn wire_command(command: AgentCommand) -> WireAgentCommand {
    match command {
        AgentCommand::Cancel { run_id } => WireAgentCommand::Cancel { run_id },
        AgentCommand::CancelAll => WireAgentCommand::CancelAll,
        AgentCommand::CancelSubagent { tool_use_id } => {
            WireAgentCommand::CancelSubagent { tool_use_id }
        }
        AgentCommand::RetryNow => WireAgentCommand::RetryNow,
        AgentCommand::CacheWarming(mode) => WireAgentCommand::CacheWarming { mode },
        AgentCommand::PrefixChanged => WireAgentCommand::PrefixChanged,
    }
}

/// `command` as a remote controller asks it. A reload and a shutdown are the host's own.
fn wire_mcp(command: McpCommand) -> Result<WireMcpCommand, ControlError> {
    Ok(match command {
        McpCommand::Toggle { server, enabled } => WireMcpCommand::Toggle { server, enabled },
        McpCommand::Reconnect { server } => WireMcpCommand::Reconnect { server },
        McpCommand::TrustOnce { server } => WireMcpCommand::TrustOnce { server },
        McpCommand::TrustProject { server } => WireMcpCommand::TrustProject { server },
        McpCommand::Reject { server } => WireMcpCommand::Reject { server },
        McpCommand::Reload { .. } | McpCommand::Shutdown { .. } => {
            return Err(ControlError::Unsupported(UnsupportedControl::Mcp));
        }
    })
}

/// `signal` as a remote controller sends it: what a person did. The rest the session's own
/// front end derives from what it runs.
fn wire_signal(signal: SessionSignal) -> Result<WireAutomationSignal, ControlError> {
    match signal {
        SessionSignal::HumanInput => Ok(WireAutomationSignal::HumanInput),
        SessionSignal::Pause {
            by: PauseSource::User,
        } => Ok(WireAutomationSignal::Pause),
        _ => Err(ControlError::Unsupported(UnsupportedControl::Automation)),
    }
}

/// `query` as the host reads it: a preview's models by spec, which the host resolves.
fn wire_query(query: SessionQuery) -> WireQuery {
    match query {
        SessionQuery::ToolsPreview(selection) => WireQuery::ToolsPreview {
            profile: selection.profile,
            model: selection.model.spec(),
            chat_model: selection.chat_model.spec(),
            thinking: selection.thinking.to_string(),
            mode: selection.mode.project(),
            session_plan: selection.session_plan,
            cwd: selection.cwd,
        },
        SessionQuery::Context(key) => WireQuery::Context {
            task_id: match key {
                ContextKey::Main => None,
                ContextKey::Task(task_id) => Some(task_id.to_string()),
            },
        },
        SessionQuery::SubagentHistory => WireQuery::SubagentHistory,
        SessionQuery::RequestPrefix(task_id) => WireQuery::RequestPrefix {
            task_id: task_id.as_deref().map(str::to_owned),
        },
        SessionQuery::PendingRequest(request_id) => WireQuery::PendingRequest { request_id },
    }
}

fn wire_hold(hold: ControllerHold) -> WireHold {
    match hold {
        ControllerHold::NextTurn(ready) => WireHold::NextTurn { ready },
        ControllerHold::AutomaticRuns { ready, heard } => WireHold::AutomaticRuns { ready, heard },
        ControllerHold::AutomationDelivery(ready) => WireHold::AutomationDelivery { ready },
        ControllerHold::Peer { blocked, paused } => WireHold::Peer { blocked, paused },
        ControllerHold::Submissions { prompt, goal } => WireHold::Submissions { prompt, goal },
        ControllerHold::Dispatch(allowed) => WireHold::Dispatch { allowed },
        ControllerHold::DecidesImplement(decides) => WireHold::DecidesImplement { decides },
        ControllerHold::Implement(implement) => WireHold::Implement {
            chosen_by: implement.chosen_by,
            opening: implement.opening.and_then(|opening| {
                Some(WireImplementOpening {
                    seq: opening.autopilot_event.as_ref()?.seq,
                    text: opening.first_text_content()?.to_owned(),
                })
            }),
        },
    }
}

/// `images` with their bytes inline, as the host takes an image (S5).
fn inlined(images: &[caudra_providers::ImageSource]) -> Vec<caudra_providers::ImageSource> {
    images.iter().map(|image| image.inlined()).collect()
}

/// What `input` asks, its images and PDFs with their bytes, for the host to resolve as its own
/// front end's prompt (C5, S5).
/// The operation that asks the host's queue what a copy's tab asked of the queue it shows.
pub(super) fn queue_operation(ask: QueueAsk) -> WireOperation {
    use WireOperation as Op;
    match ask {
        QueueAsk::Remove(id) => Op::QueueRemove {
            id,
            expected_revision: None,
            task_id: None,
        },
        QueueAsk::Hold(id) => Op::QueueHold {
            id,
            expected_revision: None,
        },
        QueueAsk::Release(id) => Op::QueueRelease {
            id,
            expected_revision: None,
        },
        QueueAsk::BeginEdit(id) => Op::QueueBeginEdit {
            id,
            expected_revision: None,
            task_id: None,
        },
        QueueAsk::CancelEdit(id) => Op::QueueCancelEdit {
            id,
            expected_revision: None,
            task_id: None,
        },
        QueueAsk::FinishEdit { id, message } => Op::QueueFinishEdit {
            id,
            expected_revision: None,
            prompt: queued_prompt(message),
            task_id: None,
        },
        QueueAsk::Admission { id, admission } => Op::QueueSetAdmission {
            id,
            expected_revision: None,
            admission,
            task_id: None,
        },
        QueueAsk::Move { id, up } => Op::QueueMove {
            id,
            expected_revision: None,
            up,
            task_id: None,
        },
        QueueAsk::Delivery(delivery) => Op::QueueSetDelivery {
            together: delivery == QueueDelivery::TogetherNextTurn,
            expected_revision: None,
            task_id: None,
        },
        QueueAsk::Submit {
            input,
            admission,
            displayed,
            ..
        } => Op::QueueSubmit {
            prompt: input_prompt(&input),
            admission,
            plan_choice: None,
            displayed,
        },
        QueueAsk::Compact(_) => Op::Compact,
        QueueAsk::Task { task_id, ask } => task_operation(task_id, ask),
    }
}

/// The operation that asks the host what a copy's tab asked of the guidance waiting for the
/// host's task `task_id`, naming the host's ids.
pub(super) fn task_operation(task_id: String, ask: TaskAsk) -> WireOperation {
    use WireOperation as Op;
    let task_id = Some(task_id);
    match ask {
        TaskAsk::Remove(id) => Op::QueueRemove {
            id,
            expected_revision: None,
            task_id,
        },
        TaskAsk::BeginEdit(id) => Op::QueueBeginEdit {
            id,
            expected_revision: None,
            task_id,
        },
        TaskAsk::FinishEdit { id, draft } => Op::QueueFinishEdit {
            id,
            expected_revision: None,
            prompt: queued_prompt(QueuedMessage {
                text: draft.text,
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: draft.paste_ranges,
            }),
            task_id,
        },
        TaskAsk::CancelEdit(id) => Op::QueueCancelEdit {
            id,
            expected_revision: None,
            task_id,
        },
        TaskAsk::Move { id, up } => Op::QueueMove {
            id,
            expected_revision: None,
            up,
            task_id,
        },
        TaskAsk::Promote(id) => Op::QueueSetAdmission {
            id,
            expected_revision: None,
            admission: PromptAdmission::Interrupt,
            task_id,
        },
        TaskAsk::Delivery(delivery) => Op::QueueSetDelivery {
            together: delivery == QueueDelivery::TogetherNextTurn,
            expected_revision: None,
            task_id,
        },
    }
}

fn input_prompt(input: &AgentInput) -> WirePrompt {
    WirePrompt {
        text: input.message.clone(),
        message_id: input.message_id,
        images: inlined(&input.images),
        documents: input.documents.iter().map(WireDocument::from).collect(),
        mentions: input.mentions.clone(),
        commits: input.commits.clone(),
        paste_ranges: input.paste_ranges.clone(),
        plan: input.plan.clone(),
        preamble: input.preamble.iter().map(Project::project).collect(),
        prompt: input.prompt.as_deref().cloned(),
    }
}

fn queued_prompt(message: QueuedMessage) -> WirePrompt {
    let QueuedMessage {
        text,
        images,
        mentions,
        commits,
        paste_ranges,
    } = message;
    WirePrompt {
        text,
        message_id: None,
        images: inlined(&images),
        documents: Vec::new(),
        mentions,
        commits,
        paste_ranges,
        plan: None,
        preamble: Vec::new(),
        prompt: None,
    }
}

fn queue_prompt(prompt: QueuePrompt) -> WirePrompt {
    match prompt {
        QueuePrompt::Draft(message) => queued_prompt(message),
        QueuePrompt::Prepared(input) | QueuePrompt::Shown(input) => input_prompt(&input),
    }
}

/// The newer of the session's queue as the host listed it last and as the snapshot the copy
/// installed last holds it. Both carry the host's revisions, and a resync installs a snapshot
/// with no listing after it.
fn listing(queue: &CopiedQueue, events: &SessionEvents) -> QueueListing {
    let snapshot = events.snapshot();
    let installed = snapshot.queue.map_or_else(
        || QueueListing {
            revision: snapshot.queue_revision.unwrap_or_default(),
            delivery: QueueDelivery::default(),
            entries: Vec::new(),
        },
        |listing| *listing,
    );
    queue
        .host_listing()
        .filter(|listed| listed.revision >= installed.revision)
        .unwrap_or(installed)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use caudra_agent::native::{FromWire, WireQueueListing};
    use caudra_agent::session::control::{Leave, PlanChoice, QueueListing, QueuedMode};
    use caudra_agent::session::queue::queue;
    use caudra_agent::session::session_queue::SessionQueue;
    use caudra_agent::session::snapshot::SessionSnapshot;
    use caudra_agent::task_guidance::TaskGuidanceListing;
    use caudra_agent::{AgentMode, QueueItemId};
    use caudra_agent::{QueueChangeRefusal, SteeringQueueEntry};
    use caudra_providers::{DocumentSource, ImageMediaType, ImageSource, ThinkingConfig};
    use caudra_storage::id::ControllerId;
    use flume::Receiver;
    use test_case::test_case;

    use super::*;
    use crate::e2e::remote::shown;
    use crate::native::rpc::{WireRequest, WireTaskOperation};

    const QUEUE_REVISION: u64 = 4;
    const PLAN_FILE: &str = "plan.md";
    const IMAGE_DATA: &str = "aW1hZ2U=";
    const STALE_LISTING: &str =
        "a remote tab must list the host's newest queue, each prompt's mode and attachments too";
    const SENT: &str = "what a remote tab answers itself must never reach the host";
    const NOT_AT_ONCE: &str = "a remote tab answers this itself, at once";
    const SAID: &str = "said on the remote tab";
    const FORM: &str = "the question form as it stands";
    const DOCUMENT_URL: &str = "media://brief.pdf";
    const DOCUMENT_NAME: &str = "brief.pdf";
    const DOCUMENT_BYTES: &str = "JVBERi0xLjQ=";
    const TASK: &str = "task-1";
    const RUN_ID: u64 = 1;
    const FIRST_GUIDANCE: &str = "check the parser";
    const SECOND_GUIDANCE: &str = "and the lexer";
    const HOST_IDS_UNNAMED: &str =
        "a task ask must name the task and the host's id, and go out before a later guide";
    const CANCEL_FIRST: &str =
        "a cancel must reach the host behind every queue edit the tab asked before it";

    fn remote(snapshot: SessionSnapshot) -> (RemoteControl, Receiver<WireRequest>) {
        remote_listing(snapshot, CopiedQueue::default())
    }

    fn remote_listing(
        snapshot: SessionSnapshot,
        queue: CopiedQueue,
    ) -> (RemoteControl, Receiver<WireRequest>) {
        let (requests, sent) = Requests::unserved();
        (
            RemoteControl::new(requests, SessionEvents::new(snapshot), queue, shown(), None),
            sent,
        )
    }

    fn listed(control: &RemoteControl) -> QueueListing {
        let (reply, replied) = ControlReply::channel();
        control
            .request(SessionRequest::Command(SessionCommand::Queue(
                QueueRequest::List { reply },
            )))
            .unwrap();
        replied.try_recv().expect(NOT_AT_ONCE).unwrap()
    }

    /// What a remote tab answered `command` with, and whether it sent the host nothing.
    fn answered_alone<T>(
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    ) -> (Result<T, ControlError>, bool) {
        let (control, sent) = remote(SessionSnapshot::default());
        let (reply, replied) = ControlReply::channel();
        control
            .request(SessionRequest::Command(command(reply)))
            .unwrap();
        (replied.try_recv().expect(NOT_AT_ONCE), sent.is_empty())
    }

    fn refusal<T>(command: impl FnOnce(ControlReply<T>) -> SessionCommand) -> (String, bool) {
        let (answer, unsent) = answered_alone(command);
        (
            answer
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default(),
            unsent,
        )
    }

    #[test_case(
        || refusal(|reply| SessionCommand::Vacate {
            root: PathBuf::new(),
            destination: None,
            deadline: Instant::now(),
            leave: Leave::pair().1,
            reply,
        }),
        UnsupportedControl::Vacate ;
        "vacate"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::SaveClientState { state: Box::default(), reply }),
        UnsupportedControl::ClientState ;
        "save_client_state"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Transition {
            transition: Transition::Restore {
                history: Vec::new(),
                rewrite_generation: 0,
                model: None,
            },
            reply,
        }),
        UnsupportedControl::ResetHistory ;
        "restore"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Goal(GoalRequest::Announce { reply })),
        UnsupportedControl::GoalState ;
        "goal_announce"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Queue(QueueRequest::ControllerHold {
            controller: ControllerId::generate(),
            generation: 0,
            change: HoldChange::Release,
            reply,
        })),
        UnsupportedControl::Queue ;
        "hold_release"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Queue(QueueRequest::Place {
            id: QueueItemId::new(),
            expected_revision: None,
            before: None,
            reply,
        })),
        UnsupportedControl::QueuedPrompts ;
        "place"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Queue(QueueRequest::Release {
            id: QueueItemId::new(),
            expected_revision: None,
            reply,
        })),
        UnsupportedControl::QueuedPrompts ;
        "send_held"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Queue(QueueRequest::Get { id: QueueItemId::new(), reply })),
        UnsupportedControl::QueuedPrompts ;
        "get"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Queue(QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(with_document())),
            admission: PromptAdmission::Steer,
            controller: None,
            plan_choice: Some(PlanChoice::Stop),
            reply,
        })),
        UnsupportedControl::PlanChoice ;
        "plan_choice"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::Mcp {
            command: McpCommand::Shutdown { ack: flume::unbounded().0 },
            reply,
        }),
        UnsupportedControl::Mcp ;
        "mcp_shutdown"
    )]
    #[test_case(
        || refusal(|reply| SessionCommand::AutomationSignal { signal: SessionSignal::Saved, reply }),
        UnsupportedControl::Automation ;
        "derived_signal"
    )]
    fn a_remote_tab_refuses_what_its_host_keeps_by_name(
        refused: fn() -> (String, bool),
        capability: UnsupportedControl,
    ) {
        let (refusal, unsent) = refused();

        assert_eq!(refusal, ControlError::Unsupported(capability).to_string());
        assert!(unsent, "{SENT}");
    }

    #[test]
    fn a_remote_tab_offers_its_queue_but_not_its_queued_prompts() {
        let (control, _sent) = remote(SessionSnapshot::default());

        let capabilities = control.capabilities();

        assert!(capabilities.supports(&UnsupportedControl::Queue));
        assert!(!capabilities.supports(&UnsupportedControl::QueuedPrompts));
    }

    #[test]
    fn a_remote_tab_lists_the_queue_its_copy_holds() {
        let listing = QueueListing {
            revision: QUEUE_REVISION,
            delivery: QueueDelivery::TogetherNextTurn,
            entries: Vec::new(),
        };
        let (control, sent) = remote(SessionSnapshot {
            queue_revision: Some(QUEUE_REVISION),
            queue: Some(Box::new(listing.clone())),
            ..SessionSnapshot::default()
        });

        assert_eq!(listed(&control), listing);
        assert!(sent.is_empty(), "{SENT}");
    }

    /// A controller lists a linked session's queue from the host's newest listing or, once a
    /// resync installed a newer snapshot with no listing after it, from that snapshot, and
    /// trusts each entry's attachments to tell whether a text edit loses one.
    #[test_case(false ; "listed_by_the_host")]
    #[test_case(true ; "resynced_since")]
    fn a_remote_tab_lists_the_host_s_newest_queue_with_each_prompt_s_mode_and_attachments(
        resynced: bool,
    ) {
        let (sender, _receiver) = queue();
        let host = SessionQueue::new(sender, Arc::default(), Arc::new(|| None));
        let snapshot = |host: &SessionQueue| SessionSnapshot {
            queue: Some(Box::new(host.listing())),
            ..SessionSnapshot::default()
        };
        let (control, sent) = remote_listing(snapshot(&host), CopiedQueue::default());
        let plan_with_image = || AgentInput {
            mode: AgentMode::Plan(PathBuf::from(PLAN_FILE)),
            images: vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))],
            ..with_document()
        };
        host.submit(plan_with_image(), PromptAdmission::Queue, None)
            .unwrap();
        let sent_listing = serde_json::to_value(host.listing().project()).unwrap();
        let read: WireQueueListing = serde_json::from_value(sent_listing).unwrap();
        control
            .queue
            .install(1, QueueListing::from_wire(read).unwrap(), None);
        if resynced {
            host.submit(plan_with_image(), PromptAdmission::Queue, None)
                .unwrap();
            control.events.install(snapshot(&host), 0);
        }

        let listing = listed(&control);

        assert_eq!(listing, host.listing(), "{STALE_LISTING}");
        for entry in &listing.entries {
            assert_eq!(entry.mode, Some(QueuedMode::Plan), "{STALE_LISTING}");
            assert_eq!(entry.attachments.images, 1, "{STALE_LISTING}");
        }
        assert!(sent.is_empty(), "{SENT}");
    }

    /// A PDF a prompt carries, with its bytes.
    fn with_document() -> AgentInput {
        AgentInput {
            paste_ranges: Vec::new(),
            message: SAID.into(),
            message_id: None,
            mode: AgentMode::Build,
            plan: None,
            images: Vec::new(),
            documents: vec![DocumentSource {
                url: DOCUMENT_URL.into(),
                filename: Some(DOCUMENT_NAME.into()),
                page_count: 1,
                stored: None,
                data: Some(DOCUMENT_BYTES.into()),
            }],
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking: ThinkingConfig::Off,
            fast: false,
            prompt: None,
            resume: false,
        }
    }

    fn said_prompt(documents: Vec<WireDocument>) -> WirePrompt {
        WirePrompt {
            text: SAID.into(),
            message_id: None,
            images: Vec::new(),
            documents,
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
            plan: None,
            preamble: Vec::new(),
            prompt: None,
        }
    }

    fn task_target() -> TaskTarget {
        TaskTarget {
            task_id: SAID.into(),
            invocation_id: SAID.into(),
            generation: 1,
        }
    }

    #[test_case(
        SessionCommand::SetTitle { title: SAID.into(), reply: ControlReply::ignored() }.into(),
        WireOperation::SetTitle { title: SAID.into() } ;
        "title"
    )]
    #[test_case(
        SessionCommand::Run { command: AgentCommand::PrefixChanged, reply: ControlReply::ignored() }.into(),
        WireOperation::Run { command: WireAgentCommand::PrefixChanged } ;
        "prefix_changed"
    )]
    #[test_case(
        SessionCommand::Run { command: AgentCommand::Cancel { run_id: 1 }, reply: ControlReply::ignored() }.into(),
        WireOperation::Run { command: WireAgentCommand::Cancel { run_id: 1 } } ;
        "run_cancel"
    )]
    #[test_case(
        SessionCommand::SendInput { input: Box::new(with_document()), reply: ControlReply::ignored() }.into(),
        WireOperation::QueueSubmit {
            prompt: said_prompt(vec![WireDocument {
                url: DOCUMENT_URL.into(),
                filename: Some(DOCUMENT_NAME.into()),
                page_count: 1,
                data: Some(DOCUMENT_BYTES.into()),
            }]),
            admission: PromptAdmission::Queue,
            plan_choice: None,
            displayed: false,
        } ;
        "documents"
    )]
    #[test_case(
        SessionCommand::Aside(AsideRequest::Start {
            task_id: None,
            prompt: AsidePrompt::Clarify { ask: SAID.into(), context: FORM.into() },
            controller: None,
            reply: ControlReply::ignored(),
        }).into(),
        WireOperation::AsideStart {
            task_id: None,
            kind: WireAsideKind::Clarify { context: FORM.into() },
            header: SAID.into(),
            prompt: said_prompt(Vec::new()),
        } ;
        "clarify"
    )]
    #[test_case(
        SessionRequest::Task { target: task_target(), operation: TaskOperation::Promote, reply: ControlReply::ignored() },
        WireOperation::Task { target: task_target().into(), operation: WireTaskOperation::Promote } ;
        "task"
    )]
    #[test_case(
        SessionRequest::Workflow { request: WorkflowRequest::List, reply: ControlReply::ignored() },
        WireOperation::Workflow { request: WorkflowRequest::List } ;
        "workflow"
    )]
    #[test_case(
        SessionRequest::Automation { request: AutomationRequest::List, reply: ControlReply::ignored() },
        WireOperation::Automation { request: AutomationRequest::List } ;
        "automation"
    )]
    #[test_case(
        SessionCommand::SetPrivate { private: true, reply: ControlReply::ignored() }.into(),
        WireOperation::SetPrivate { private: true } ;
        "privacy"
    )]
    #[test_case(
        SessionCommand::Query { query: SessionQuery::Context(ContextKey::task(TASK)), reply: ControlReply::ignored() }.into(),
        WireOperation::Query { query: WireQuery::Context { task_id: Some(TASK.into()) } } ;
        "query"
    )]
    fn a_remote_tab_sends_a_command_as_its_operation_once(
        request: SessionRequest,
        operation: WireOperation,
    ) {
        let (control, sent) = remote(SessionSnapshot::default());

        control.request(request).unwrap();

        let operations: Vec<_> = sent.try_iter().map(|request| request.operation).collect();
        assert_eq!(operations, [operation]);
    }

    /// Esc asks the host to remove what waits, then cancels the run: the host takes the
    /// removal up first, or it starts the prompt the tab dropped once the cancel lands.
    #[test]
    fn a_cancel_goes_out_behind_the_queue_edits_the_tab_asked_before_it() {
        let queue = CopiedQueue::default();
        let (control, sent) = remote_listing(SessionSnapshot::default(), queue.clone());
        let waiting = QueueItemId::new();
        queue.ask_host(QueueAsk::Remove(waiting));

        control
            .run_command(AgentCommand::Cancel { run_id: RUN_ID })
            .unwrap();

        let operations: Vec<_> = sent.try_iter().map(|request| request.operation).collect();
        assert!(
            matches!(
                operations.as_slice(),
                [WireOperation::QueueRemove { id, .. }, WireOperation::Run { .. }] if *id == waiting
            ),
            "{CANCEL_FIRST}: {operations:?}"
        );
    }

    /// A change a remote tab makes to the guidance waiting for a task its host runs.
    #[derive(Clone, Copy, Debug)]
    enum TaskChange {
        Remove,
        BeginEdit,
        FinishEdit,
        CancelEdit,
        Move,
        Promote,
        Delivery,
    }

    impl TaskChange {
        fn make(self, queue: &CopiedQueue, id: QueueItemId) -> Result<(), QueueChangeRefusal> {
            match self {
                Self::Remove => queue.remove_task_item(TASK, id),
                Self::BeginEdit => queue.begin_task_edit(TASK, id).map(drop),
                Self::FinishEdit => queue.finish_task_edit(TASK, id, SAID.into()),
                Self::CancelEdit => queue.cancel_task_edit(TASK, id),
                Self::Move => queue.move_task_item(TASK, id, false),
                Self::Promote => queue.promote_task_item(TASK, id),
                Self::Delivery => queue.toggle_task_delivery(TASK).map(drop),
            }
        }

        /// What the host hears asked of the guidance it lists as `id`.
        fn asked(self, id: QueueItemId) -> WireOperation {
            let task_id = Some(TASK.to_owned());
            match self {
                Self::Remove => WireOperation::QueueRemove {
                    id,
                    expected_revision: None,
                    task_id,
                },
                Self::BeginEdit => WireOperation::QueueBeginEdit {
                    id,
                    expected_revision: None,
                    task_id,
                },
                Self::FinishEdit => WireOperation::QueueFinishEdit {
                    id,
                    expected_revision: None,
                    prompt: WirePrompt {
                        text: SAID.into(),
                        ..WirePrompt::default()
                    },
                    task_id,
                },
                Self::CancelEdit => WireOperation::QueueCancelEdit {
                    id,
                    expected_revision: None,
                    task_id,
                },
                Self::Move => WireOperation::QueueMove {
                    id,
                    expected_revision: None,
                    up: false,
                    task_id,
                },
                Self::Promote => WireOperation::QueueSetAdmission {
                    id,
                    expected_revision: None,
                    admission: PromptAdmission::Interrupt,
                    task_id,
                },
                Self::Delivery => WireOperation::QueueSetDelivery {
                    together: true,
                    expected_revision: None,
                    task_id,
                },
            }
        }
    }

    fn waiting(id: QueueItemId, text: &str) -> SteeringQueueEntry {
        SteeringQueueEntry {
            id,
            text: text.into(),
            paste_ranges: Vec::new(),
            editing: false,
            admission: PromptAdmission::Steer,
            from_agent: false,
        }
    }

    #[test_case(TaskChange::Remove ; "remove")]
    #[test_case(TaskChange::BeginEdit ; "begin_edit")]
    #[test_case(TaskChange::FinishEdit ; "finish_edit")]
    #[test_case(TaskChange::CancelEdit ; "cancel_edit")]
    #[test_case(TaskChange::Move ; "move")]
    #[test_case(TaskChange::Promote ; "promote")]
    #[test_case(TaskChange::Delivery ; "delivery")]
    fn a_task_ask_names_the_task_and_host_id(change: TaskChange) {
        let queue = CopiedQueue::default();
        let (control, sent) = remote_listing(SessionSnapshot::default(), queue.clone());
        let host = [QueueItemId::new(), QueueItemId::new()];
        queue.install(
            queue.read_listing(),
            QueueListing {
                revision: QUEUE_REVISION,
                delivery: QueueDelivery::Separate,
                entries: Vec::new(),
            },
            Some(vec![(
                TASK.to_owned(),
                TaskGuidanceListing {
                    revision: QUEUE_REVISION,
                    items: vec![
                        waiting(host[0], FIRST_GUIDANCE),
                        waiting(host[1], SECOND_GUIDANCE),
                    ],
                    delivery: QueueDelivery::Separate,
                },
            )]),
        );
        let shown = queue.task_listing(TASK).expect(HOST_IDS_UNNAMED).items[0].id;

        change.make(&queue, shown).expect(HOST_IDS_UNNAMED);
        control
            .request(
                SessionCommand::GuideTask {
                    task_id: TASK.into(),
                    message: QueuedMessage {
                        text: SAID.into(),
                        images: Vec::new(),
                        mentions: Vec::new(),
                        commits: Vec::new(),
                        paste_ranges: Vec::new(),
                    },
                    interrupt: false,
                    reply: ControlReply::ignored(),
                }
                .into(),
            )
            .unwrap();

        let operations: Vec<_> = sent.try_iter().map(|request| request.operation).collect();
        assert_ne!(shown, host[0], "{HOST_IDS_UNNAMED}");
        assert!(
            matches!(
                operations.as_slice(),
                [asked, WireOperation::GuideTask { .. }] if *asked == change.asked(host[0])
            ),
            "{HOST_IDS_UNNAMED}: {operations:?}"
        );
    }
}
