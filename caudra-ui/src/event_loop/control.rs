use std::convert::identity;
#[cfg(test)]
use std::ops::ControlFlow;
use std::path::Path;
use std::slice;
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

use caudra_acp::NativeAttachment;
use caudra_agent::native::QueueAsk;
#[cfg(test)]
use caudra_agent::session::SessionEvent;
use caudra_agent::session::SessionSelection;
#[cfg(test)]
use caudra_agent::session::control::VacateRequest;
use caudra_agent::session::control::{
    AgentCommand, AutomationControl, AutopilotReceipt, AutopilotRequest, CancelOutcome,
    CancelTarget, ControlError, ControlReply, Controller, GoalAdmission, GoalRequest, LiveCommand,
    ModeModel, ModeSelected, QueueAdmission, QueueControl, QueueDraft, QueueItem, QueueListing,
    QueueOutcome, QueuePrompt, QueueReceipt, QueueRefusal, QueueRequest, QueueWithdrawal,
    RemoteDirectoryChange, RestoreOutcome, Restored, RunControl, SessionCommand, SessionModel,
    TaskSwitched, Transition, TransitionReceipt, UnsupportedControl, WorkspaceRebindTarget,
};
use caudra_agent::session::goal::autopilot_owns;
use caudra_agent::session::restore_guard::SiblingHold;
use caudra_agent::session::transition::Swap;
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::{AgentInput, PromptAdmission, QueueItemId, SettingsChange};
use caudra_providers::provider::from_model;
use caudra_providers::{HistoryItem, Model, ThinkingConfig};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{SessionLease, StoredMode, normalize_title};
use caudra_storage::thinking::StoredThinking;
use caudra_workspace::WorkspaceCursor;
use flume::{Receiver, Selector, Sender};

use crate::agent::{AgentHandles, ModelSlot, REOPEN_ABANDONED, ReopenAttach, Reopening};
use crate::app::queue::{
    HELD_QUEUE_ERR, NO_QUEUE_ERR, QueuedSubmission, REPLACE_BUSY_ERR, SubmissionEffect,
    SubmitOutcome, UNTAGGED_RUN,
};
use crate::app::step::{Finish, Landed, Restore, Restoring, Step};
use crate::app::{App, Msg};
use crate::components::{Action, LoadedSession, Status};

use super::restore_hold::{RestoreHoldRequest, RuntimeRestoreHold};
#[cfg(test)]
use super::vacate_hook::VacateAsk;
use super::{
    EventLoop, SessionRuntime, SessionTransition, SpawnCtx, answer_off_loop, canonical_cwd,
    cwd_change_blocker, matching_remote_workspace_quiescent, matching_workspace_quiescent,
    prepend_preamble,
};

const PROFILE_FIXED: &str = "System prompt is fixed by --system-prompt-profile for this invocation";
const PROFILE_BUSY: &str =
    "Cannot switch system prompt while the session has active or queued work";
const GOAL_QUEUE_OUTCOME: &str = "A prompt returned a deferred goal outcome";
const WORKSPACE_CURSOR_CHANGED: &str = "cd: workspace cursor changed while resolving the directory";
const WORKSPACE_ACQUIRED_WORK: &str =
    "cd: session acquired active or queued work while resolving the directory";
const RESTORE_EFFECT_INVALID: &str = "History restore returned an unsupported action";
#[cfg(test)]
const NO_RUNTIME_RESTORE: &str = "the tab started no restore its runtime runs";
#[cfg(test)]
const CONTROL_DEADLINE: Duration = Duration::from_secs(30);
#[cfg(test)]
const CONTROL_UNANSWERED: &str = "the tab's session never answered its controller";
#[cfg(test)]
const NEVER_SHOWN: &str = "the tab never showed what its session's runtime put in force";

struct SessionControls<'a> {
    sessions: &'a mut [SessionRuntime],
    ctx: &'a SpawnCtx,
}

impl SessionControls<'_> {
    /// Applies the tab's own `command` at once, landing the step it starts, and answers it.
    fn apply_own<T>(
        &mut self,
        index: usize,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    ) -> Result<T, ControlError> {
        let (reply, answer) = ControlReply::channel();
        self.apply(index, command(reply));
        answer.try_recv().unwrap_or(Err(ControlError::Closed))
    }

    /// Applies `command`, landing the step it starts before it returns. A step the tab took
    /// before lands on the loop's wake instead.
    fn apply(&mut self, index: usize, command: SessionCommand) {
        let stepping = self.sessions[index].stepping();
        self.start(index, command);
        if stepping {
            return;
        }
        if let Err(error) = self.finish_step(index) {
            self.sessions[index].app.flash(error.to_string());
        }
    }

    /// Waits session `index`'s step out, holding the tabs of a workspace for a restore a
    /// runtime runs meanwhile.
    fn finish_step(&mut self, index: usize) -> Result<Option<TransitionReceipt>, ControlError> {
        while let Some(step) = &self.sessions[index].app.step {
            let waited = step
                .select(Selector::new(), Ok)
                .recv(
                    &self.ctx.restore_holds.received,
                    |request| Err(request.ok()),
                )
                .wait();
            match waited {
                Ok(Landed::RestoreReserved(reserved)) => {
                    self.land_restore_reserved(index, reserved);
                }
                Ok(landed) => {
                    if let Some(receipt) = self.sessions[index].land_step(landed, self.ctx)? {
                        return Ok(Some(receipt));
                    }
                }
                Err(Some(RestoreHoldRequest::Hold { session, reply })) => {
                    self.hold_for_runtime_restore(session, reply);
                }
                Err(_) => {}
            }
        }
        Ok(None)
    }

    /// Lands the restore the tab at `index` asked its runtime for itself, answering how it
    /// ended as the tab's own restore ends, which a controller would have heard.
    #[cfg(test)]
    fn land_own_restore(&mut self, index: usize) -> Result<RestoreOutcome, ControlError> {
        let (reply, answer) = ControlReply::channel();
        let Some(Step::RuntimeRestore { finish, .. }) = &mut self.sessions[index].app.step else {
            panic!("{NO_RUNTIME_RESTORE}");
        };
        *finish = Finish::Controller(reply);
        self.finish_step(index)?;
        answer
            .try_recv()
            .unwrap_or(Err(ControlError::Closed))
            .map(|restored| restored.outcome)
    }

    /// Applies `command`. A revert, unrevert or rewind starts a step that lands later.
    fn start(&mut self, index: usize, command: SessionCommand) {
        let (restore, reply) = match command {
            SessionCommand::Rewind { message, reply } => (Restore::Rewind { message }, reply),
            SessionCommand::Revert { at, mode, reply } => (Restore::Revert { at, mode }, reply),
            SessionCommand::Unrevert { reply } => (Restore::Unrevert, reply),
            command => return self.sessions[index].apply_own_command(command, self.ctx),
        };
        self.restore(index, restore, Finish::Controller(reply));
    }

    /// Starts the restore once the tabs sharing session `index`'s workspace are held still off
    /// the loop, unless the runtime that restores the session holds them.
    fn restore(&mut self, index: usize, restore: Restore, finish: Finish) {
        if self.sessions[index].app.runtime_records_events() {
            return self.sessions[index].start_restore(restore, finish, self.ctx);
        }
        match self.hold_workspace(index) {
            Ok(holding) => {
                self.sessions[index].app.step = Some(Step::RestoreReserving {
                    restore,
                    finish,
                    reserved: answer_off_loop(holding),
                });
            }
            Err(error) => finish.answer(Err(error), &mut self.sessions[index].app),
        }
    }

    /// Starts the restore session `index` reserved its workspace's tabs for, once they are
    /// held still and still quiet.
    fn land_restore_reserved(
        &mut self,
        index: usize,
        reserved: Result<Vec<SessionTransition>, ControlError>,
    ) {
        let Some(Step::RestoreReserving {
            restore, finish, ..
        }) = self.sessions[index].app.step.take()
        else {
            return;
        };
        match reserved.and_then(|transitions| {
            self.refuse_busy_workspace(index)?;
            Ok(transitions)
        }) {
            Ok(transitions) => {
                self.sessions[index].restore_transitions = transitions;
                self.reinstall_peers();
                self.sessions[index].start_restore(restore, finish, self.ctx);
            }
            Err(error) => finish.answer(Err(error), &mut self.sessions[index].app),
        }
    }

    /// Holds the tabs sharing `session`'s workspace still for a restore its runtime runs, as a
    /// restore the tab runs holds them, until the runtime lets go of the hold. `reply` hears
    /// the hold once they are held off the loop, `None` while one of them works, the tab's wait
    /// on this very restore aside.
    fn hold_for_runtime_restore(&mut self, session: SessionId, reply: Sender<Option<SiblingHold>>) {
        let Some(index) = self
            .sessions
            .iter()
            .position(|runtime| runtime.id() == session)
        else {
            let _ = reply.send(None);
            return;
        };
        let mut restoring = self.sessions[index]
            .app
            .step
            .take_if(|step| matches!(step, Step::RuntimeRestore { .. }));
        let held = self.hold_workspace(index);
        if let (
            Some(Step::RuntimeRestore { refused_by, .. }),
            Err(ControlError::Busy { session_id }),
        ) = (&mut restoring, &held)
        {
            *refused_by = Some(*session_id);
        }
        if restoring.is_some() {
            self.sessions[index].app.step = restoring;
        }
        let Ok(holding) = held else {
            let _ = reply.send(None);
            return;
        };
        let (hold, held) = RuntimeRestoreHold::new(self.ctx.restore_holds.requests.clone());
        self.sessions[index].runtime_restore = held;
        self.reinstall_peers();
        smol::spawn(async move {
            let hold = hold.over(holding.await);
            let _ = reply.send(hold.map(|hold| Box::new(hold) as SiblingHold));
        })
        .detach();
    }

    fn reinstall_peers(&mut self) {
        for runtime in self.sessions.iter_mut() {
            runtime.close_peer();
            runtime.install_peer();
        }
    }

    /// Reserves every tab sharing session `index`'s workspace, as a future that waits on no
    /// tab's loop, refused as busy while one of them is not quiet.
    fn hold_workspace(
        &self,
        index: usize,
    ) -> Result<
        impl Future<Output = Result<Vec<SessionTransition>, ControlError>> + Send + 'static,
        ControlError,
    > {
        self.refuse_busy_workspace(index)?;
        let target = &self.sessions[index].app.state.session;
        let mut held = Vec::new();
        for runtime in self.sessions.iter() {
            let session = &runtime.app.state.session;
            let same_workspace = match target.workspace_binding() {
                Some(binding) => session
                    .workspace_binding()
                    .is_some_and(|other| binding.exact_scope_eq(other)),
                None => {
                    canonical_cwd(Path::new(&target.cwd)).map_err(ControlError::Failed)?
                        == canonical_cwd(Path::new(&session.cwd)).map_err(ControlError::Failed)?
                }
            };
            if same_workspace {
                held.push((runtime.id(), runtime.handles.transition_source(true)));
            }
        }
        Ok(async move {
            let mut transitions = Vec::with_capacity(held.len());
            for (session_id, source) in held {
                transitions.push(
                    SessionTransition::reserve_held(source)
                        .await
                        .map_err(|_| ControlError::Busy { session_id })?,
                );
            }
            Ok(transitions)
        })
    }

    /// Refuses as busy while a tab sharing session `index`'s workspace is not quiet.
    fn refuse_busy_workspace(&self, index: usize) -> Result<(), ControlError> {
        let target = &self.sessions[index].app.state.session;
        for (sibling, runtime) in self.sessions.iter().enumerate() {
            let session = &runtime.app.state.session;
            let quiescent = runtime.quiescent() && (sibling == index || !runtime.restore_pending());
            let group_quiescent = match target.workspace_binding() {
                Some(binding) => matching_remote_workspace_quiescent(
                    binding,
                    [(session.workspace_binding(), quiescent)],
                ),
                None => matching_workspace_quiescent(
                    &canonical_cwd(Path::new(&target.cwd)).map_err(ControlError::Failed)?,
                    [(Path::new(&session.cwd), quiescent)],
                ),
            };
            if !group_quiescent {
                return Err(ControlError::Busy {
                    session_id: runtime.id(),
                });
            }
        }
        Ok(())
    }
}

impl EventLoop<'_> {
    fn controls(&mut self) -> SessionControls<'_> {
        SessionControls {
            sessions: &mut self.sessions,
            ctx: &self.ctx,
        }
    }

    /// See [`SessionControls::hold_for_runtime_restore`].
    pub(super) fn hold_for_runtime_restore(
        &mut self,
        session: SessionId,
        reply: Sender<Option<SiblingHold>>,
    ) {
        self.controls().hold_for_runtime_restore(session, reply);
    }

    /// See [`SessionControls::land_restore_reserved`].
    pub(super) fn land_restore_reserved(
        &mut self,
        index: usize,
        reserved: Result<Vec<SessionTransition>, ControlError>,
    ) {
        self.controls().land_restore_reserved(index, reserved);
    }

    /// See [`SessionControls::apply_own`].
    pub(super) fn apply_own<T>(
        &mut self,
        index: usize,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    ) -> Result<T, ControlError> {
        self.controls().apply_own(index, command)
    }

    /// Applies the tab's own `command`, landing its reply on the tab through `land` once the
    /// session answered, without the loop waiting for it.
    pub(super) fn apply_own_then<T: Send + 'static>(
        &mut self,
        index: usize,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
        land: impl FnOnce(&mut SessionRuntime, Result<T, ControlError>) + Send + 'static,
    ) {
        let (reply, answer) = ControlReply::channel();
        self.controls().apply(index, command(reply));
        self.ctx
            .replies
            .land(&mut self.sessions[index], answer, land);
    }

    /// Starts the tab's own `command`, whose step lands later.
    pub(super) fn start_own(&mut self, index: usize, command: SessionCommand) {
        self.controls().start(index, command);
    }

    /// Starts the tab's own revert, unrevert or rewind.
    pub(super) fn start_restore(&mut self, index: usize, restore: Restore) {
        self.controls().restore(index, restore, Finish::Native);
    }
}

/// Refuses a change of directory while any of the sessions at `moving` works or holds a
/// revert.
pub(super) fn refuse_busy_rebind(
    sessions: &[SessionRuntime],
    moving: &[usize],
) -> Result<(), ControlError> {
    match cwd_change_blocker(moving.iter().map(|&index| {
        let runtime = &sessions[index];
        (
            runtime.quiescent(),
            runtime.app.state.session.meta.pending_revert.is_some(),
        )
    })) {
        Some(error) => Err(ControlError::Failed(error.into())),
        None => Ok(()),
    }
}

/// Holds the sessions at `moving` still for a change of directory, as
/// [`refuse_busy_rebind`] lets it.
#[cfg(test)]
pub(super) fn prepare_workspace_rebind(
    sessions: &[SessionRuntime],
    moving: &[usize],
) -> Result<Vec<SessionTransition>, ControlError> {
    refuse_busy_rebind(sessions, moving)?;
    moving
        .iter()
        .map(|&index| {
            let handles = &sessions[index].handles;
            smol::block_on(SessionTransition::reserve_held(
                handles.transition_source(true),
            ))
            .map_err(ControlError::Failed)
        })
        .collect()
}

impl SessionRuntime {
    /// Takes what the person typed, and puts what it selected in force.
    pub(super) fn handle_native_input(&mut self, msg: Msg) -> Vec<Action> {
        let queued = self.app.queue.revision();
        let actions = self.app.update(msg);
        self.app.announce_queue_change(queued);
        self.commit_selection();
        actions
    }

    /// Starts `command` as the tab's own, as [`EventLoop::start_own`] does.
    #[cfg(test)]
    pub(super) fn start_own(&mut self, command: SessionCommand, ctx: &SpawnCtx) {
        SessionControls {
            sessions: slice::from_mut(self),
            ctx,
        }
        .start(0, command);
    }

    /// Applies `request` as the tab's own command, as a key the person pressed does, landing
    /// the replies the tab waits on until it is answered.
    #[cfg(test)]
    pub(super) fn own<T>(
        &mut self,
        request: impl FnOnce(ControlReply<T>) -> SessionCommand,
        ctx: &SpawnCtx,
    ) -> Result<T, ControlError> {
        let (reply, answer) = ControlReply::channel();
        SessionControls {
            sessions: slice::from_mut(self),
            ctx,
        }
        .apply(0, request(reply));
        loop {
            if let Ok(answered) = answer.try_recv() {
                return answered;
            }
            let next = Selector::new()
                .recv(&answer, |answered| {
                    ControlFlow::Break(answered.unwrap_or(Err(ControlError::Closed)))
                })
                .recv(&ctx.replies.received, ControlFlow::Continue)
                .wait_timeout(CONTROL_DEADLINE)
                .expect(CONTROL_UNANSWERED);
            match next {
                ControlFlow::Break(answered) => return answered,
                ControlFlow::Continue(landing) => landing
                    .expect(CONTROL_UNANSWERED)
                    .land(slice::from_mut(self)),
            }
        }
    }

    /// Sends `request` as another controller of the tab does, straight to the session's
    /// runtime, and follows the tab's events until the runtime answers.
    #[cfg(test)]
    pub(super) fn control<T>(
        &mut self,
        request: impl FnOnce(ControlReply<T>) -> SessionCommand,
        ctx: &SpawnCtx,
    ) -> Result<T, ControlError> {
        let (reply, response) = ControlReply::channel();
        self.handles
            .runtime_control()
            .request(request(reply).into())?;
        self.follow_until_answered(&response, ctx)
    }

    #[cfg(test)]
    fn follow_until_answered<T>(
        &mut self,
        response: &Receiver<Result<T, ControlError>>,
        ctx: &SpawnCtx,
    ) -> Result<T, ControlError> {
        enum Next<T> {
            Answered(Result<T, ControlError>),
            Event(SessionEvent),
            Hold(Option<RestoreHoldRequest>),
            Vacate(Option<VacateAsk>),
            PersonPrompted(Option<Controller>),
        }
        loop {
            let selector = Selector::new()
                .recv(response, |answer| {
                    Next::Answered(answer.unwrap_or(Err(ControlError::Closed)))
                })
                .recv(&ctx.restore_holds.received, |request| {
                    Next::Hold(request.ok())
                })
                .recv(&ctx.vacates.received, |ask| Next::Vacate(ask.ok()))
                .recv(&self.handles.person_prompts, |prompter| {
                    Next::PersonPrompted(prompter.ok().flatten())
                });
            let next = self
                .handles
                .agent_rx
                .select(selector, |event| match event {
                    Ok(event) => Next::Event(event),
                    Err(_) => Next::Answered(Err(ControlError::Closed)),
                })
                .wait_timeout(CONTROL_DEADLINE)
                .expect(CONTROL_UNANSWERED);
            match next {
                Next::Answered(answer) => {
                    while let Ok(event) = self.handles.agent_rx.try_recv_event() {
                        self.follow_session_event(event);
                    }
                    return answer;
                }
                Next::Event(event) => self.follow_session_event(event),
                Next::Hold(request) => self.hear_restore_hold(request, ctx),
                Next::Vacate(Some(VacateAsk {
                    request:
                        VacateRequest {
                            root,
                            destination,
                            deadline,
                            leave,
                            reply,
                        },
                    ..
                })) => self.start_own(
                    SessionCommand::Vacate {
                        root,
                        destination,
                        deadline,
                        leave,
                        reply,
                    },
                    ctx,
                ),
                Next::Vacate(None) => {}
                Next::PersonPrompted(prompter) => self.app.hear_person_prompt(prompter.as_ref()),
            }
        }
    }

    /// Holds the tab for a restore its runtime runs, as the event loop does.
    #[cfg(test)]
    pub(super) fn hear_restore_hold(
        &mut self,
        request: Option<RestoreHoldRequest>,
        ctx: &SpawnCtx,
    ) {
        if let Some(RestoreHoldRequest::Hold { session, reply }) = request {
            SessionControls {
                sessions: slice::from_mut(self),
                ctx,
            }
            .hold_for_runtime_restore(session, reply);
        }
    }

    /// Follows the tab's events until `shown` holds of its screen: what the runtime announces
    /// can reach the tab after its answer.
    #[cfg(test)]
    pub(super) fn follow_until(&mut self, shown: impl Fn(&App) -> bool) {
        while !shown(&self.app) {
            let event = self
                .handles
                .agent_rx
                .select(Selector::new(), Result::ok)
                .wait_timeout(CONTROL_DEADLINE)
                .ok()
                .flatten()
                .expect(NEVER_SHOWN);
            self.follow_session_event(event);
        }
    }

    #[cfg(test)]
    fn follow_session_event(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::Envelope(envelope) => {
                drop(self.handle_agent(Box::new(envelope.into_envelope())));
                self.commit_selection();
            }
            SessionEvent::Boundary(snapshot) => drop(self.follow_session_boundary(&snapshot)),
        }
    }

    /// Applies the tab's own `command`, refused while the tab leaves for a removal when it
    /// would start work, and puts what it selected in force.
    fn apply_own_command(&mut self, command: SessionCommand, ctx: &SpawnCtx) {
        if self.app.being_removed && command.starts_work() {
            command.reject(ControlError::BeingRemoved);
            return;
        }
        self.commit_selection();
        self.apply_command(command, ctx);
        self.commit_selection();
    }

    fn session_model(&self) -> SessionModel {
        SessionModel {
            model: self.app.state.model.clone(),
            thinking: self.app.state.thinking.clone(),
            fast: self.app.state.fast,
        }
    }

    fn apply_command(&mut self, command: SessionCommand, ctx: &SpawnCtx) {
        match command {
            SessionCommand::SetModel { spec, reply } => {
                reply.send(
                    self.change_model_with(&spec, App::select_model, ctx)
                        .map(|()| self.session_model())
                        .map_err(ControlError::Failed),
                );
            }
            SessionCommand::SetMode {
                mode,
                plan,
                model,
                reply,
            } => {
                reply.send(self.select_mode(mode, plan, model));
            }
            SessionCommand::SetThinking { thinking, reply } => {
                reply.send(
                    self.app
                        .set_thinking(&thinking)
                        .map_err(ControlError::Failed),
                );
            }
            SessionCommand::SetFast { fast, reply } => {
                reply.send(self.app.set_fast(fast).map_err(ControlError::Failed));
            }
            SessionCommand::Rewind { message, reply } => {
                self.restore_now(Restore::Rewind { message }, reply, ctx);
            }
            SessionCommand::Revert { at, mode, reply } => {
                self.restore_now(Restore::Revert { at, mode }, reply, ctx);
            }
            SessionCommand::Unrevert { reply } => {
                self.restore_now(Restore::Unrevert, reply, ctx);
            }
            SessionCommand::Fork { at, into, reply } => {
                reply.send(self.app.control_fork(at, into.map(|into| *into)));
            }
            SessionCommand::Transition { transition, reply } => {
                reply.send(self.transition(transition, ctx));
            }
            command @ SessionCommand::Aside(_) => self.handles.forward(command),
            SessionCommand::Goal(request) => self.apply_goal_request(request),
            command @ SessionCommand::Autopilot {
                request: AutopilotRequest::Engage { goal: Some(_) },
                ..
            } if !self.app.runtime_in_process => self.handles.forward(command),
            SessionCommand::Autopilot { request, reply } => {
                let goal = match request {
                    AutopilotRequest::Engage {
                        goal: Some(condition),
                    } => {
                        let condition = condition.trim();
                        let outcome = self.app.admit_goal(condition);
                        self.app
                            .engage_autopilot(autopilot_owns(&self.app.state.goal, condition));
                        Some(self.finish_goal_submission(outcome))
                    }
                    AutopilotRequest::Engage { goal: None } => {
                        self.app.engage_autopilot_alone();
                        None
                    }
                    AutopilotRequest::EngageOwningGoal => {
                        self.app.engage_autopilot(true);
                        None
                    }
                    AutopilotRequest::Stop { .. } => {
                        self.app.stop_autopilot_by_command();
                        None
                    }
                    AutopilotRequest::Settle { seq, outcome } => {
                        self.app.settle_autopilot_decision(seq, outcome);
                        None
                    }
                };
                reply.send(Ok(AutopilotReceipt {
                    engaged: self.app.state.autopilot.is_engaged(),
                    goal,
                }));
            }
            command @ SessionCommand::GuideTask { .. } => self.handles.forward(command),
            command @ SessionCommand::Query { .. } => self.handles.forward(command),
            SessionCommand::Queue(request) => self.apply_queue_request(request),
            SessionCommand::RunLearner { reply } => match self.app.prepare_learner_run() {
                Ok(()) => self.handles.forward(SessionCommand::RunLearner { reply }),
                Err(error) => reply.send(Err(ControlError::Failed(error))),
            },
            SessionCommand::Conversation {
                task_id: Some(task_id),
                command: LiveCommand::Switch(change),
                reply,
            } => self.switch_task(task_id, *change, reply, drop, ctx),
            SessionCommand::SwitchTask {
                task_id,
                change,
                reply,
            } => self.switch_task(task_id, *change, reply, identity, ctx),
            command @ (SessionCommand::Conversation {
                task_id: None,
                command: LiveCommand::Switch(_),
                ..
            }
            | SessionCommand::SwitchConversation { task_id: None, .. }) => {
                self.handles.forward(command);
            }
            SessionCommand::Conversation {
                task_id,
                command: LiveCommand::RetryNow,
                reply,
            } => {
                self.app.retry_chat(task_id);
                reply.send(Ok(()));
            }
            SessionCommand::AutomationSignal { signal, reply } => {
                self.handles.automation_signal(signal);
                reply.send(Ok(()));
            }
            SessionCommand::SwitchConversation {
                task_id: Some(task_id),
                model,
                thinking,
                reply,
            } => {
                let change = (|| {
                    let route = model
                        .map(|spec| {
                            ctx.resolve_model(&spec)
                                .map(|(model, provider)| (provider, model))
                        })
                        .transpose()?;
                    let thinking = thinking
                        .map(|thinking| {
                            StoredThinking::parse_setting(&thinking)
                                .map(ThinkingConfig::from)
                                .map_err(|error| error.to_string())
                        })
                        .transpose()?;
                    Ok(SettingsChange { route, thinking })
                })()
                .map_err(ControlError::Failed);
                match change {
                    Ok(change) => self.switch_task(task_id, change, reply, drop, ctx),
                    Err(error) => reply.send(Err(error)),
                }
            }
            SessionCommand::SendInput { input, reply } => {
                reply.send(self.send_prepared_input(input, None).map(drop));
            }
            SessionCommand::Compact { reply } => {
                self.reset_run_notifications();
                let compacting = self.handles.queue.compact(None, None);
                if let Ok(id) = compacting {
                    self.app.queue.ask_host(QueueAsk::Compact(id));
                }
                reply.send(compacting.map(drop));
            }
            SessionCommand::Run { command, reply } => {
                reply.send(self.handles.run_command(command));
            }
            SessionCommand::CancelRun { target, reply } => {
                reply.send(Ok(self.cancel_target(target)));
            }
            SessionCommand::SetTitle { title, reply } => {
                let title = normalize_title(&title);
                let (forwarded, answer) = ControlReply::channel();
                self.handles.forward(SessionCommand::SetTitle {
                    title: title.clone(),
                    reply: forwarded,
                });
                ctx.replies.land(self, answer, move |runtime, named| {
                    if named.is_ok() {
                        runtime.app.state.session_mut().set_title(title);
                    }
                    reply.send(named);
                });
            }
            SessionCommand::ReloadSettings { settings, reply } => {
                self.handles.adopt_mcp(settings.mcp.as_ref());
                self.handles
                    .forward(SessionCommand::ReloadSettings { settings, reply });
            }
            command @ (SessionCommand::Answer { .. }
            | SessionCommand::PermissionAnswer { .. }
            | SessionCommand::Mcp { .. }
            | SessionCommand::Peer { .. }
            | SessionCommand::ClientSpend(_)) => {
                self.handles.forward(command);
            }
            SessionCommand::Vacate {
                root,
                destination,
                deadline,
                leave,
                reply,
            } => self.vacate(root, destination, deadline, leave, reply),
            SessionCommand::SaveClientState { reply, .. } => reply.send(Err(
                ControlError::Unsupported(UnsupportedControl::ClientState),
            )),
            SessionCommand::SetPrivate { reply, .. } => {
                reply.send(Err(ControlError::Unsupported(UnsupportedControl::Privacy)))
            }
            SessionCommand::HoldForRemoval { reply, .. } => {
                reply.send(Err(ControlError::Unsupported(UnsupportedControl::Vacate)))
            }
            SessionCommand::HoldTransition { reply, .. } => {
                reply.send(Err(ControlError::Unsupported(UnsupportedControl::Tasks)))
            }
            SessionCommand::CommitSelection { reply, .. } => reply.send(Err(
                ControlError::Unsupported(UnsupportedControl::SelectSettings),
            )),
            SessionCommand::AdoptSelection { reply } => reply.send(Ok(())),
        }
    }

    /// The session's runtime moves the task, running or stopped. The App shows what it did
    /// once it answered, and `reply` hears it as `answered` puts it.
    fn switch_task<T: Send + 'static>(
        &mut self,
        task_id: String,
        change: SettingsChange,
        reply: ControlReply<T>,
        answered: fn(TaskSwitched) -> T,
        ctx: &SpawnCtx,
    ) {
        let (forwarded, answer) = ControlReply::channel();
        self.handles.forward(SessionCommand::SwitchTask {
            task_id: task_id.clone(),
            change: Box::new(change.clone()),
            reply: forwarded,
        });
        ctx.replies.land(self, answer, move |runtime, switched| {
            if let Ok(switched) = &switched {
                runtime.app.task_switched(&task_id, change, switched);
            }
            reply.send(switched.map(answered));
        });
    }

    pub(super) fn send_prepared_input(
        &mut self,
        mut input: Box<AgentInput>,
        controller: Option<Controller>,
    ) -> Result<QueueItemId, ControlError> {
        self.reset_run_notifications();
        prepend_preamble(&mut input.preamble, self.app.shell.drain_results());
        let asked = self.app.queue.remote.as_ref().map(|_| input.clone());
        let _changing = self.app.queue.changing();
        let id = self.handles.queue.push(QueueItem::Message {
            text: input.message.clone(),
            image_count: input.images.len(),
            input,
            run_id: UNTAGGED_RUN,
            admission: PromptAdmission::Queue,
            displayed: true,
            prepared: false,
            controller,
        })?;
        if let Some(input) = asked {
            self.app.queue.ask_host(QueueAsk::Submit {
                id,
                input,
                admission: PromptAdmission::Queue,
                displayed: true,
            });
        }
        Ok(id)
    }

    pub(super) fn change_model_with(
        &mut self,
        spec: &str,
        select: fn(&mut App, &Model),
        ctx: &SpawnCtx,
    ) -> Result<(), String> {
        let (new_model, provider) = ctx.resolve_model(spec)?;
        let replaced = self.handles.model_slot.load().model.spec();
        let app = &mut self.app;
        let thinking = app.state.thinking.clone();
        select(app, &new_model);
        app.record_recent_model(spec);
        app.forward_main_model(
            &replaced,
            SettingsChange {
                route: Some((Arc::clone(&provider), new_model.clone())),
                thinking: (app.state.thinking != thinking).then(|| app.state.thinking.clone()),
            },
        );
        self.handles.model_slot.store(Arc::new(ModelSlot {
            model: new_model,
            provider,
            home: None,
        }));
        self.commit_selection();
        Ok(())
    }

    /// Puts what the app selected in force in the session's runtime, which its runs read, and
    /// has the runtime select the mode the person picked, in the plan the tab keeps.
    pub(super) fn commit_selection(&mut self) {
        let state = &self.app.state;
        self.handles
            .commit_selection(&state.model, &state.thinking, state.fast);
        self.app.commit_mode_pick();
    }

    /// The host of a joined tab puts a pick in force once its session settles, so it hears
    /// first that the tab keeps the session from settling, as the tab's own loop would not
    /// put the pick in force.
    fn hold_unsettled_host(&self) {
        if !self.app.runtime_in_process && !self.next_turn_ready() {
            self.handles.allow_next_turn(false);
        }
    }

    /// Has the session's runtime select `mode`, planning in `plan` if the tab names one and
    /// leaving the session on the model `model` names, and shows what it selected.
    fn select_mode(
        &mut self,
        mode: StoredMode,
        plan: Option<PlanTarget>,
        model: ModeModel,
    ) -> Result<ModeSelected, ControlError> {
        self.hold_unsettled_host();
        let (forwarded, answer) = ControlReply::channel();
        self.handles.forward(SessionCommand::SetMode {
            mode,
            plan,
            model,
            reply: forwarded,
        });
        let selected = answer.recv().unwrap_or(Err(ControlError::Closed))?;
        self.app.adopt_mode_selected(&selected.mode);
        Ok(selected)
    }

    /// Shows the pick another controller made as the tab's own; see
    /// [`AgentHandles::adopt_selection`].
    pub(super) fn adopt_selection(&mut self, selection: &SessionSelection) {
        let state = &self.app.state;
        let shown = SessionModel {
            model: state.model.clone(),
            thinking: state.thinking.clone(),
            fast: state.fast,
        };
        if let Some(picked) = self.handles.adopt_selection(selection, shown) {
            self.app.adopt_pick(&picked);
        }
    }

    /// Serves a controller's queue request, and tells every controller of the change it made.
    fn apply_queue_request(&mut self, request: QueueRequest) {
        let queued = self.app.queue.revision();
        self.serve_queue_request(request);
        self.app.announce_queue_change(queued);
    }

    fn serve_queue_request(&mut self, request: QueueRequest) {
        let queue = self.handles.queue.sender().clone();
        let dispatch = (request.expected_revision().is_some()
            || matches!(
                &request,
                QueueRequest::List { .. } | QueueRequest::WithdrawController { .. }
            ))
        .then(|| queue.lock_dispatch());
        if let Some(expected) = request.expected_revision() {
            let actual = queue.revision().get();
            if expected != actual {
                request.reject(ControlError::StaleQueue { expected, actual });
                return;
            }
            if let Some(id) = request.edited_entry()
                && self
                    .app
                    .queue
                    .snapshot_entries()
                    .iter()
                    .any(|entry| entry.id == id && entry.editing)
            {
                request.reject(ControlError::QueueEditing { id });
                return;
            }
        }
        match request {
            QueueRequest::List { reply } => reply.send(Ok(QueueListing {
                entries: self.app.queue.snapshot_entries(),
                revision: queue.revision().get(),
                delivery: queue.delivery(),
            })),
            QueueRequest::WithdrawController { controller, reply } => {
                let removed = self.app.withdraw_controller_prompts(controller);
                self.handles.queue.release_holds(controller);
                reply.send(Ok(QueueWithdrawal {
                    revision: queue.revision().get(),
                    removed,
                }));
            }
            QueueRequest::ControllerHold {
                controller,
                generation,
                change,
                reply,
            } => reply.send(Ok(self
                .handles
                .queue
                .change_holds(controller, generation, change))),
            QueueRequest::Compact {
                message_id,
                controller,
                reply,
            } => {
                if !self.app.queue.is_connected() {
                    reply.send(Err(ControlError::Closed));
                    return;
                }
                let _dispatch = queue.lock_dispatch();
                self.reset_run_notifications();
                let id = match self
                    .handles
                    .queue
                    .compact(Some(message_id), Some(controller))
                {
                    Ok(id) => id,
                    Err(error) => {
                        reply.send(Err(error));
                        return;
                    }
                };
                self.reply_queue_admission(
                    reply,
                    QueueOutcome::Queued(QueueReceipt {
                        id,
                        position: queue.len(),
                    }),
                );
            }
            QueueRequest::Submit {
                prompt,
                admission,
                controller,
                plan_choice,
                reply,
            } => {
                if !self.app.queue.is_connected() {
                    self.reply_queue_admission(reply, QueueOutcome::Refused(QueueRefusal::Closed));
                    return;
                }
                let outcome = match prompt {
                    QueuePrompt::Draft(message) => self.app.submit_controller_prompt(
                        message,
                        admission,
                        controller,
                        plan_choice,
                    ),
                    QueuePrompt::Prepared(input) | QueuePrompt::Shown(input) => self
                        .app
                        .submit_prepared_prompt(input, admission, controller, plan_choice),
                };
                let result = match outcome {
                    SubmitOutcome::Started(effects) => {
                        let id = match self.apply_submission_effects(effects) {
                            Some(Ok(id)) => id,
                            Some(Err(error)) => {
                                reply.send(Err(error));
                                return;
                            }
                            None => {
                                reply.send(Err(ControlError::Failed(GOAL_QUEUE_OUTCOME.into())));
                                return;
                            }
                        };
                        QueueOutcome::Started {
                            id,
                            run_id: self.app.run_id,
                        }
                    }
                    SubmitOutcome::Queued(Some(QueuedSubmission { receipt, admission })) => {
                        match admission {
                            PromptAdmission::Steer => QueueOutcome::Steered(receipt),
                            PromptAdmission::Queue | PromptAdmission::Interrupt => {
                                QueueOutcome::Queued(receipt)
                            }
                        }
                    }
                    SubmitOutcome::Replacing {
                        effects,
                        id: Some(id),
                    } => {
                        self.apply_submission_effects(effects);
                        QueueOutcome::Replaced {
                            id,
                            run_id: self.app.run_id,
                        }
                    }
                    SubmitOutcome::NeedsModeDecision(_) => {
                        QueueOutcome::Refused(QueueRefusal::PlanChoice)
                    }
                    SubmitOutcome::RunRefused(error) => {
                        QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(error))
                    }
                    SubmitOutcome::Rejected(reason) => QueueOutcome::Refused(match reason {
                        NO_QUEUE_ERR => QueueRefusal::Closed,
                        HELD_QUEUE_ERR => QueueRefusal::Held,
                        REPLACE_BUSY_ERR => QueueRefusal::Busy,
                        reason => QueueRefusal::AdmissionBlocked(reason.into()),
                    }),
                    SubmitOutcome::Queued(None) | SubmitOutcome::Replacing { id: None, .. } => {
                        reply.send(Err(ControlError::Failed(GOAL_QUEUE_OUTCOME.into())));
                        return;
                    }
                };
                self.reply_queue_admission(reply, result);
            }
            QueueRequest::Edit {
                id, input, reply, ..
            } => {
                reply.send(Ok(self.app.edit_main_queue_item(id, input)));
            }
            QueueRequest::BeginEdit { id, reply, .. } => {
                reply.send(Ok(self.app.queue.begin_edit(id).map(|input| {
                    let (draft, images) = input.into_parts();
                    QueueDraft {
                        text: draft.text,
                        paste_ranges: draft.paste_ranges,
                        images,
                    }
                })))
            }
            QueueRequest::FinishEdit {
                id, message, reply, ..
            } => reply.send(Ok(self.app.queue.finish_edit(id, message))),
            QueueRequest::CancelEdit { id, reply, .. } => {
                reply.send(Ok(self.app.queue.cancel_edit(id)))
            }
            QueueRequest::Move { id, up, reply, .. } => {
                reply.send(Ok(self.app.queue.move_item(id, up)))
            }
            QueueRequest::Place {
                id, before, reply, ..
            } => reply.send(self.app.queue.place_item(id, before)),
            QueueRequest::Release { id, reply, .. } => {
                reply.send(self.app.send_held_for_controller(id))
            }
            QueueRequest::Get { id, reply } => reply.send(self.app.queue.input(id)),
            QueueRequest::Remove { id, reply, .. } => {
                reply.send(Ok(self.app.remove_main_queue_item(id)))
            }
            QueueRequest::SetAdmission {
                id,
                admission: PromptAdmission::Interrupt,
                reply,
                ..
            } => {
                let taken = self.app.take_for_controller_takeover(id);
                drop(dispatch);
                match taken.and_then(|taken| self.app.take_over_for_controller(id, taken)) {
                    Ok(effects) => {
                        self.apply_submission_effects(effects);
                        reply.send(Ok(true));
                    }
                    Err(error) => reply.send(Err(error)),
                }
            }
            QueueRequest::SetAdmission {
                id,
                admission,
                reply,
                ..
            } => reply.send(Ok(self.app.set_main_queue_admission(id, admission))),
            QueueRequest::Pause { paused, reply } => {
                self.handles.queue.sender().set_paused(paused);
                reply.send(Ok(()));
            }
            QueueRequest::SetDelivery {
                delivery, reply, ..
            } => {
                self.app.set_main_queue_delivery(delivery);
                reply.send(Ok(()));
            }
            QueueRequest::Hold { id, reply, .. } => reply.send(Ok(self.app.queue.hold_item(id))),
        }
    }

    fn reply_queue_admission(&self, reply: ControlReply<QueueAdmission>, outcome: QueueOutcome) {
        self.handles.events.with_sequence(|sequence| {
            reply.send(Ok(QueueAdmission { outcome, sequence }));
        });
    }

    fn apply_goal_request(&mut self, request: GoalRequest) {
        match request {
            set @ GoalRequest::Set { .. } if !self.app.runtime_in_process => {
                self.handles.forward(SessionCommand::Goal(set));
            }
            GoalRequest::Set { condition, reply } => {
                let outcome = self.app.admit_goal(condition.trim());
                reply.send(Ok(self.finish_goal_submission(outcome)));
            }
            GoalRequest::Clear { reply } => self
                .app
                .clear_goal_state(move |_, cleared| reply.send(cleared)),
            GoalRequest::SetContinuationLimit { limit, reply } => {
                self.app.set_goal_continuation_limit(limit, reply);
            }
            announce @ GoalRequest::Announce { .. } => {
                announce.reject(ControlError::Unsupported(UnsupportedControl::GoalState));
            }
        }
    }

    fn finish_goal_submission(&mut self, outcome: SubmitOutcome) -> GoalAdmission {
        match outcome {
            SubmitOutcome::Started(effects) => {
                self.apply_submission_effects(effects);
                GoalAdmission::Started {
                    run_id: self.app.run_id,
                }
            }
            SubmitOutcome::Queued(_) => GoalAdmission::Pending,
            SubmitOutcome::Replacing { effects, .. } => {
                self.apply_submission_effects(effects);
                GoalAdmission::Pending
            }
            SubmitOutcome::NeedsModeDecision(_) => GoalAdmission::Refused(QueueRefusal::PlanChoice),
            SubmitOutcome::Rejected(reason) => GoalAdmission::Refused(match reason {
                NO_QUEUE_ERR => QueueRefusal::Closed,
                HELD_QUEUE_ERR => QueueRefusal::Held,
                REPLACE_BUSY_ERR => QueueRefusal::Busy,
                reason => QueueRefusal::AdmissionBlocked(reason.into()),
            }),
            SubmitOutcome::RunRefused(error) => {
                GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(error))
            }
        }
    }

    fn apply_submission_effects(
        &mut self,
        effects: Vec<SubmissionEffect>,
    ) -> Option<Result<QueueItemId, ControlError>> {
        let mut submitted = None;
        for effect in effects {
            match effect {
                SubmissionEffect::SendInput { input, controller } => {
                    submitted = Some(self.send_prepared_input(input, controller));
                }
                SubmissionEffect::CancelRun { run_id } => {
                    self.cancel_run(run_id);
                }
            }
        }
        submitted
    }

    /// Issues only the run it stops: the id the app numbers its next run with stays unissued
    /// until that run starts, so no other controller's cancel reaches it first.
    pub(super) fn cancel_run(&mut self, run_id: u64) {
        self.notifications.reset();
        let run_id = self.latest_run(run_id);
        self.handles.cancels.issue(run_id);
        let _ = self.handles.run_command(AgentCommand::Cancel { run_id });
    }

    /// The run a cancel the app issued for `run_id` stops: one the session started since, which
    /// the app has not heard from yet, goes in its place, so the app waits for its end and
    /// numbers its runs on after it.
    pub(super) fn latest_run(&mut self, run_id: u64) -> u64 {
        let run_id = self
            .handles
            .cancels
            .current()
            .map_or(run_id, |running| running.max(run_id));
        self.app.run_id = self.app.run_id.max(run_id + 1);
        if let Some(cancelling) = &mut self.app.cancelling_run {
            *cancelling = run_id;
        }
        run_id
    }

    /// The app knows which run is live, since it admits them. The agent's
    /// cancels reach it whether or not it has started: the id a draining
    /// native cancel hands its kept queue starts cancelled, and a cancel of
    /// the current run while one drains answers as the session's runtime does.
    fn cancel_target(&mut self, target: CancelTarget) -> CancelOutcome {
        let draining = self.app.cancelling_run.is_some();
        let current = (!draining
            && (self.app.status == Status::Streaming
                || self.handles.queue.sender().is_processing()))
        .then_some(self.app.run_id);
        let run_id = match target {
            CancelTarget::Current => match current {
                Some(run_id) => run_id,
                None if draining => return self.handles.cancels.cancel(CancelTarget::Current),
                None => return CancelOutcome::Idle,
            },
            CancelTarget::Run(run_id) if run_id > self.app.run_id => {
                return CancelOutcome::NotIssued;
            }
            CancelTarget::Run(run_id)
                if run_id == self.app.run_id && (current.is_some() || draining) =>
            {
                run_id
            }
            CancelTarget::Run(_) => return CancelOutcome::Stale { current },
        };
        self.handles.cancels.issue(run_id);
        self.handles.cancels.cancel(CancelTarget::Run(run_id))
    }

    pub(super) fn cancel_task(&mut self, task_id: String) {
        if let Some(task) = self
            .app
            .session_tasks()
            .and_then(|tasks| tasks.resident_status(&task_id))
        {
            self.app.kill_task(&task);
            return;
        }
        let _ = self.handles.run_command(AgentCommand::CancelSubagent {
            tool_use_id: task_id,
        });
    }

    /// Starts `restore` as the session's step, answering `finish` once it lands.
    fn start_restore(&mut self, restore: Restore, finish: Finish, ctx: &SpawnCtx) {
        match self.app.start_restore(restore, finish) {
            Some(restoring) => self.finish_restore(restoring, ctx),
            None => self.handles.allow_next_turn(self.next_turn_ready()),
        }
    }

    /// [`Self::start_restore`], answering `reply` before it returns.
    fn restore_now(&mut self, restore: Restore, reply: ControlReply<Restored>, ctx: &SpawnCtx) {
        self.start_restore(restore, Finish::Controller(reply), ctx);
        let mut controls = SessionControls {
            sessions: slice::from_mut(self),
            ctx,
        };
        if let Err(error) = controls.finish_step(0) {
            self.app.flash(error.to_string());
        }
    }

    /// The tab follows the restore, then whoever asked for it hears how it ended.
    fn finish_restore(&mut self, Restoring { finish, ended }: Restoring, ctx: &SpawnCtx) {
        let ended = self.finish_history_control(ended, ctx);
        finish.answer(ended, &mut self.app);
    }

    fn finish_history_control(
        &mut self,
        result: Result<(RestoreOutcome, Vec<Action>), ControlError>,
        ctx: &SpawnCtx,
    ) -> Result<RestoreOutcome, ControlError> {
        let (outcome, actions) = result?;
        for action in actions {
            let Action::LoadSession(loaded) = action else {
                return Err(ControlError::Failed(RESTORE_EFFECT_INVALID.into()));
            };
            self.load_history(*loaded, ctx)?;
        }
        Ok(outcome)
    }

    pub(super) fn load_history(
        &mut self,
        loaded: LoadedSession,
        ctx: &SpawnCtx,
    ) -> Result<TransitionReceipt, ControlError> {
        let model = self.loaded_model(&loaded, ctx);
        let rewrite_generation = self.app.state.session.meta.rewrite_generation;
        self.restore(loaded.messages, rewrite_generation, model, ctx)
    }

    /// [`Self::load_history`] for the tab's own action: a session the tab switched to opens
    /// once the one it retires has stopped, without the tab waiting for it.
    pub(super) fn take_up_history(
        &mut self,
        loaded: LoadedSession,
        ctx: &SpawnCtx,
    ) -> Result<(), ControlError> {
        if self.handles.runs_session(self.app.state.session.id) {
            return self.load_history(loaded, ctx).map(drop);
        }
        let model = self.loaded_model(&loaded, ctx);
        self.adopt_reopened_model(model);
        self.start_open_session(ctx);
        Ok(())
    }

    fn loaded_model(&self, loaded: &LoadedSession, ctx: &SpawnCtx) -> Option<Arc<ModelSlot>> {
        if loaded.model_spec != self.handles.model_slot.load().model.spec()
            && ctx.model_policy.allows(&loaded.model_spec)
            && let Ok(mut model) = Model::from_spec(&loaded.model_spec)
            && let Ok(provider) = from_model(&mut model, ctx.timeouts)
        {
            Some(Arc::new(ModelSlot {
                model,
                provider: Arc::from(provider),
                home: None,
            }))
        } else {
            None
        }
    }

    pub(super) fn apply_prepared_command<T>(
        &mut self,
        request: impl FnOnce(ControlReply<T>) -> SessionCommand,
        ctx: &SpawnCtx,
    ) -> Result<T, ControlError> {
        let (reply, response) = ControlReply::channel();
        self.apply_own_command(request(reply), ctx);
        response.try_recv().map_err(|_| ControlError::Closed)?
    }

    /// Holds this tab's background tasks still off the loop for a move it makes alone, once
    /// it may move.
    pub(super) fn reserve_own_rebind(
        &self,
    ) -> Result<Receiver<Result<SessionTransition, String>>, ControlError> {
        self.refuse_busy_rebind()?;
        Ok(SessionTransition::reserve_background_off_loop(
            &self.handles,
        ))
    }

    /// Refuses a move to another directory while the session works or holds a revert.
    pub(super) fn refuse_busy_rebind(&self) -> Result<(), ControlError> {
        match cwd_change_blocker([(
            self.quiescent(),
            self.app.state.session.meta.pending_revert.is_some(),
        )]) {
            Some(error) => Err(ControlError::Failed(error.into())),
            None => Ok(()),
        }
    }

    /// Moves the session to `target` while `_reserved` holds it still.
    pub(super) fn apply_prepared_workspace_rebind(
        &mut self,
        target: WorkspaceRebindTarget,
        _reserved: &SessionTransition,
        ctx: &SpawnCtx,
    ) -> Result<TransitionReceipt, ControlError> {
        self.apply_prepared_command(
            |reply| SessionCommand::Transition {
                transition: Transition::Rebind(Box::new(target)),
                reply,
            },
            ctx,
        )
    }

    /// Whether switching to the profile `name` changes anything, refused
    /// while the profile is fixed or the session busy.
    pub(super) fn profile_switch_needed(
        &self,
        name: &str,
        ctx: &SpawnCtx,
    ) -> Result<bool, ControlError> {
        if self.app.state.system_prompt_profile_name == name {
            return Ok(false);
        }
        if ctx.prompt_profile_override.is_some() {
            return Err(ControlError::Failed(PROFILE_FIXED.into()));
        }
        if !self.quiescent() {
            return Err(ControlError::Failed(PROFILE_BUSY.into()));
        }
        Ok(true)
    }

    fn transition(
        &mut self,
        transition: Transition,
        ctx: &SpawnCtx,
    ) -> Result<TransitionReceipt, ControlError> {
        match transition {
            Transition::Restore {
                history,
                rewrite_generation,
                model,
            } => self.restore(history, rewrite_generation, model, ctx),
            Transition::Rebind(target) | Transition::HeldRebind { target, .. } => {
                self.rebind(*target, ctx)
            }
            Transition::Profile { name, profile } => {
                if !self.profile_switch_needed(&name, ctx)? {
                    return Ok(self.unchanged());
                }
                self.app.state.system_prompt_profile_name.clone_from(&name);
                self.app.state.system_prompt_profile.clone_from(&profile);
                self.app.invalidate_permission_authority();
                self.app.checkpoint_now();
                let receipt = self.take_transition(
                    Swap::Profile(profile.clone()),
                    Transition::Profile {
                        name: name.clone(),
                        profile,
                    },
                )?;
                self.app.flash(format!("System prompt: {name}"));
                self.app.sync_automation_profile();
                Ok(receipt)
            }
        }
    }

    fn unchanged(&self) -> TransitionReceipt {
        TransitionReceipt {
            boundary_run_id: self.app.run_id,
            rewrite_generation: self.handles.history.load().rewrite_generation,
        }
    }

    /// Takes up `history` in place, or runs the session the app switched to
    /// on a runtime of its own.
    pub(super) fn restore(
        &mut self,
        history: Vec<HistoryItem>,
        rewrite_generation: u64,
        model: Option<Arc<ModelSlot>>,
        ctx: &SpawnCtx,
    ) -> Result<TransitionReceipt, ControlError> {
        if !self.handles.runs_session(self.app.state.session.id) {
            self.adopt_reopened_model(model);
            return self.open_session(ctx).map_err(ControlError::Failed);
        }
        self.app.release_revert_confirmation();
        if model.is_some() {
            self.app.usage_slot.store(None);
        }
        self.open_transition(|handles, app| {
            handles.restore(history, rewrite_generation, model, app)
        })
    }

    /// What a restore does ahead of opening the session the app switched to on `model`.
    fn adopt_reopened_model(&mut self, model: Option<Arc<ModelSlot>>) {
        self.app.release_revert_confirmation();
        if let Some(slot) = model {
            self.app.usage_slot.store(None);
            self.handles.model_slot.store(slot);
        }
    }

    fn rebind(
        &mut self,
        target: WorkspaceRebindTarget,
        ctx: &SpawnCtx,
    ) -> Result<TransitionReceipt, ControlError> {
        match target {
            WorkspaceRebindTarget::Local { cwd, permissions } => {
                self.refuse_busy_rebind()?;
                let on_host = Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: cwd.clone(),
                    permissions: permissions.clone(),
                }));
                self.app.install_working_directory(&cwd, permissions);
                self.app.checkpoint_now();
                let mcp = ctx.mcp_for(&cwd);
                self.handles.mcp_handle.clone_from(&mcp.handle);
                self.handles.mcp_config_errors = mcp.errors();
                self.app.adopt_mcp_reader(self.handles.mcp_reader());
                self.app.set_mcp_config_errors(mcp.errors());
                let receipt = self.take_transition(
                    Swap::Local {
                        cwd,
                        mcp: Some(mcp.handle.clone()),
                    },
                    on_host,
                );
                self.mcp = mcp;
                receipt
            }
            WorkspaceRebindTarget::Remote { previous, change } => {
                self.start_remote_cd(previous, change)?;
                self.finish_step(ctx)?.ok_or(ControlError::Closed)
            }
        }
    }

    /// Refuses a move to another remote directory the tab can no longer make, else asks the
    /// session's runtime to make it. The tab follows once the step lands.
    pub(super) fn start_remote_cd(
        &mut self,
        previous: WorkspaceCursor,
        change: Box<RemoteDirectoryChange>,
    ) -> Result<(), ControlError> {
        let current = self
            .app
            .workspace_session
            .as_ref()
            .ok_or(ControlError::Unsupported(
                UnsupportedControl::RemoteWorkspace,
            ))?;
        if current.cursor() != &previous {
            return Err(ControlError::Failed(WORKSPACE_CURSOR_CHANGED.into()));
        }
        if !self.quiescent() {
            return Err(ControlError::Failed(WORKSPACE_ACQUIRED_WORK.into()));
        }
        self.reset_run_notifications();
        let installed = change.clone();
        let moved = self.handles.request_rebind(
            WorkspaceRebindTarget::Remote { previous, change },
            &self.app,
        )?;
        self.app.step = Some(Step::RemoteCdMoving {
            change: installed,
            moved,
        });
        Ok(())
    }

    /// Takes up what the step's stage came back with: the receipt once the tab followed a
    /// move, `None` while another stage waits or once a restore was answered. An error ends the
    /// step and leaves the tab where it was.
    pub(super) fn land_step(
        &mut self,
        landed: Landed,
        ctx: &SpawnCtx,
    ) -> Result<Option<TransitionReceipt>, ControlError> {
        if let Landed::Reopened(opened) = landed {
            let Some(Step::Reopening {
                reopening,
                departing,
                ..
            }) = self.app.step.take()
            else {
                return Ok(None);
            };
            let reopened = self.finish_reopen(*reopening.attach, *opened);
            for lease in departing {
                ctx.releases.let_go(lease);
            }
            return reopened.map(Some).map_err(ControlError::Failed);
        }
        // A `/cd` moves other tabs too, which only the loop lands, so a caller that blocks
        // lets it go.
        if let Landed::Reserved(_) = landed {
            self.app.step = None;
            return Ok(None);
        }
        if let Landed::RestoreReserved(reserved) = landed {
            SessionControls {
                sessions: slice::from_mut(self),
                ctx,
            }
            .land_restore_reserved(0, reserved);
            return Ok(None);
        }
        if let Landed::Restored(restored) = landed {
            if let Some(restoring) = self.app.restore_landed(restored) {
                self.finish_restore(restoring, ctx);
            }
            return Ok(None);
        }
        if let Landed::RuntimeRestored(answered) = landed {
            let answered = *answered;
            let moved = answered.as_ref().is_ok_and(|restored| {
                restored
                    .report
                    .as_ref()
                    .is_some_and(|report| report.conversation.is_some())
            });
            if let Some(restoring) = self.app.runtime_restore_landed(answered) {
                if moved {
                    self.reset_run_notifications();
                    let receipt = self.handles.runtime_boundary();
                    self.handles.follow_boundary(&receipt, &mut self.app);
                }
                self.finish_restore(restoring, ctx);
            }
            return Ok(None);
        }
        let receipt = self.app.land_step(landed)?;
        if let Some(receipt) = &receipt {
            self.handles.follow_boundary(receipt, &mut self.app);
        }
        Ok(receipt)
    }

    /// Waits the step out, for a caller that may block.
    pub(super) fn finish_step(
        &mut self,
        ctx: &SpawnCtx,
    ) -> Result<Option<TransitionReceipt>, ControlError> {
        while let Some(step) = &self.app.step {
            let landed = step.wait();
            if let Some(receipt) = self.land_step(landed, ctx)? {
                return Ok(Some(receipt));
            }
        }
        Ok(None)
    }

    /// Moves the session at a new boundary: it takes `swap` up in process, and a copy's host
    /// takes `on_host` up as it resolves it.
    fn take_transition(
        &mut self,
        swap: Swap,
        on_host: Transition,
    ) -> Result<TransitionReceipt, ControlError> {
        self.open_transition(|handles, app| handles.transition_or_ask_host(swap, on_host, app))
    }

    /// Opens a transition's boundary through `open`, at which the session
    /// starts whatever runtimes it now owes.
    fn open_transition(
        &mut self,
        open: impl FnOnce(&mut AgentHandles, &mut App) -> Result<TransitionReceipt, ControlError>,
    ) -> Result<TransitionReceipt, ControlError> {
        self.reset_run_notifications();
        open(&mut self.handles, &mut self.app)
    }

    /// Opens the session the app holds on the host in this tab's slot, once
    /// the one it retires has stopped, and re-adopts it under its own id.
    pub(super) fn open_session(&mut self, ctx: &SpawnCtx) -> Result<TransitionReceipt, String> {
        let reopening = self.begin_reopen(ctx);
        let opened = reopening
            .opened
            .recv()
            .unwrap_or_else(|_| Err(REOPEN_ABANDONED.into()));
        self.finish_reopen(*reopening.attach, opened)
    }

    /// [`Self::open_session`] as a step: the tab takes up the session once the one it retires
    /// has stopped, and holds what it is asked meanwhile.
    pub(super) fn start_open_session(&mut self, ctx: &SpawnCtx) {
        let reopening = self.begin_reopen(ctx);
        self.app.step = Some(Step::Reopening {
            reopening,
            departing: Vec::new(),
            then: Vec::new(),
            implement: None,
        });
    }

    fn begin_reopen(&mut self, ctx: &SpawnCtx) -> Reopening {
        self.close_peer();
        self.reset_run_notifications();
        let open = ctx.attach_open(&self.app, &self.lease);
        let path_locks = Arc::clone(self.handles.path_locks());
        let tab = ctx.tab_params(
            &self.app,
            &self.mcp,
            &self.handles.model_slot,
            path_locks,
            Vec::new(),
        );
        self.handles
            .begin_open_session(&ctx.opener, open, tab, &mut self.app)
    }

    pub(super) fn finish_reopen(
        &mut self,
        attach: ReopenAttach,
        opened: Result<NativeAttachment, String>,
    ) -> Result<TransitionReceipt, String> {
        let receipt = self
            .handles
            .finish_open_session(attach, opened, &mut self.app);
        self.install_peer();
        self.withdraw_link();
        receipt
    }

    /// Lets go of `lease` once the session the tab opens no longer waits on the one it retires.
    pub(super) fn let_go_once_reopened(&mut self, lease: Arc<SessionLease>, ctx: &SpawnCtx) {
        match &mut self.app.step {
            Some(Step::Reopening { departing, .. }) => departing.push(lease),
            _ => ctx.releases.let_go(lease),
        }
    }
}

#[cfg(test)]
mod reverts;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::env;
    #[cfg(unix)]
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::thread;
    #[cfg(unix)]
    use std::time::SystemTime;
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    use caudra_acp::AcpHost;
    #[cfg(unix)]
    use caudra_acp::native::{HOLD_TRANSITION, PLAN_NOT_ON_HOST, RUN_MCP_PROMPT, VACATE_WORKTREE};
    #[cfg(unix)]
    use caudra_agent::agent::aside::AsideChange;
    use caudra_agent::background::{BackgroundTasks, MAX_REQUEST_BYTES};
    use caudra_agent::headless::{GuideError, RewindError, TitleError};
    use caudra_agent::learning::LearnerHandle;
    use caudra_agent::mcp::config::{McpConfig, RawServerConfig, RawStdioFields, RawTransport};
    use caudra_agent::mcp::start_with_config;
    #[cfg(unix)]
    use caudra_agent::peers::{ReleaseRequest, ReleaseWhen};
    use caudra_agent::prompt::profile::{BUILTIN_PROFILE_NAME, SystemPromptProfile};
    use caudra_agent::resume_testing::remote_workspace;
    use caudra_agent::session::anchor::HistoryAnchor;
    use caudra_agent::session::changes::{ChangeStores, REPEAT_TO_CONFIRM, REVERT_ADOPTED};
    use caudra_agent::session::control::{
        AgentCommand, AutomationControl, AutomationFuture, AutopilotReceipt, AutopilotRequest,
        BEING_REMOVED, CancelOutcome, CancelTarget, ControlCapabilities, ControlError,
        ControlReply, Controller, ForkInto, ForkPlace, GoalAdmission, GoalRequest, Leave,
        LiveCommand, ModeModel, ModeSelected, PENDING_MESSAGE_ERR, PlanChoice, QueueAdmission,
        QueueControl, QueueItem, QueueLane, QueueOutcome, QueuePrompt, QueueReceipt, QueueRefusal,
        QueueRequest, QueuedMessage, RemoteDirectoryChange, RestoreMode, RestoreOutcome, Restored,
        RunControl, STORED_MESSAGE_ERR, SessionCommand, SessionControl, SessionRequest,
        TaskControl, TaskFuture, TaskGuideReceipt, TaskGuideState, TaskOperation, TaskTarget,
        Transition, WorkflowControl, WorkflowFuture, WorkspaceRebindTarget,
    };
    #[cfg(unix)]
    use caudra_agent::session::control::{Departed, LeaveOrder};
    use caudra_agent::session::persist::SessionWriter;
    use caudra_agent::session::{
        SessionEvent, SessionReadResources, SessionSnapshot, SessionStateChange,
    };
    #[cfg(unix)]
    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_agent::worktree::{
        CLOSING_WITHIN, Changes, RemoveRequest, Request as WorktreeRequest,
    };
    use caudra_agent::{
        AgentEvent, AgentInput, AgentMode, CancelToken, ConversationControl, Envelope, History,
        HistorySnapshot, McpCommand, McpConfigErrors, McpPromptRef, McpServerStatus,
        PromptAdmission, QueueChangeRefusal, QueueDelivery, QueueItemId, SettingsChange,
        SubagentInfo, steering_queue,
    };
    use caudra_automation::request::{AutomationRequest, SessionSignal};
    use caudra_config::mcp::DEFAULT_TIMEOUT_MS;
    use caudra_config::{Feature, FeatureFlags, ModelPolicy, PermissionsConfig};
    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::{
        AgentError, CacheKey, ContentBlock, DocumentSource, HistoryItem, Message, Model, ModelInfo,
        ProviderEvent, RequestOptions, Role, StopReason, StreamResponse, ThinkingConfig,
    };
    use caudra_storage::background::TaskRecord;
    use caudra_storage::id::{ControllerId, MessageId, SessionId, SessionRef};
    use caudra_storage::local_documents::LocalDocumentStore;
    use caudra_storage::projects::workspace_key;
    #[cfg(unix)]
    use caudra_storage::sessions::PermissionMode;
    use caudra_storage::sessions::{
        MAX_TITLE_BYTES, RecordCoverage, SessionDatabase, SessionLease, SessionMeta,
        SessionRelocation, StoredMode,
    };
    use caudra_storage::thinking::{self, StoredThinking};
    use caudra_storage::workspace_binding::StoredWorkspaceBinding;
    use caudra_storage::{StateDir, model, state};
    use caudra_terminal_host::status::PaneState;
    use caudra_workflow::WorkflowRequest;
    use caudra_workspace::{DirectoryNavigation, WorkspaceChangeService};
    use crossterm::event::{Event, KeyCode};
    use flume::TryRecvError;
    use futures_lite::future;
    use ratatui::DefaultTerminal;
    use serde_json::Value;
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        PROFILE_BUSY, PROFILE_FIXED, SessionControls, WORKSPACE_ACQUIRED_WORK,
        WORKSPACE_CURSOR_CHANGED, prepare_workspace_rebind,
    };
    use crate::agent::{ModelSlot, shared_queue};
    #[cfg(unix)]
    use crate::app::ASKED_FROM_PREFIX;
    use crate::app::file_revert::tests::{Call, PROMPT, ScriptedChanges, Turns, script, two_turns};
    use crate::app::mode::{Mode, PlanState};
    use crate::app::prefs::Prefs;
    use crate::app::shell::ShellEvent;
    use crate::app::step::{Restore, Step};
    use crate::app::tests::{BtwScript, gated_provider, private_tempdir, remote_workspace_session};
    use crate::app::{
        App, FAST_UNSUPPORTED_MSG, Msg, REVERT_BUSY_MSG, THINKING_UNSUPPORTED_MSG, prefs,
    };
    #[cfg(unix)]
    use crate::chat::COMPACTION_BORDER_TEXT;
    use crate::components::goal_panel::NO_GOAL;
    #[cfg(unix)]
    use crate::components::test_model;
    use crate::components::usage_modal::UsageFetchState;
    use crate::components::{Action, DisplayRole, DisplaySource, Status, key};
    #[cfg(unix)]
    use crate::event_loop::WORK_NOT_RESTARTED;
    use crate::event_loop::config_reload::tests::tab_roots_only;
    #[cfg(unix)]
    use crate::event_loop::peers::RELEASE_JOINED;
    use crate::event_loop::restore_hold::RestoreHoldRequest;
    use crate::event_loop::root_mcp::RootMcp;
    use crate::event_loop::tests::{
        drive_while, idle_runtime_configured, idle_runtime_tripwired, idle_runtime_with_context,
        quiet_event_loop, stored_runtime_prepared, tripwire_writer, undrawn_terminal,
    };
    use crate::event_loop::{
        CWD_BUSY_ERR, EventLoop, GeneratedTitle, Handoff, PendingRelocation, RemovalProgress,
        SessionRuntime, SessionTransition, SpawnCtx, WORKSPACE_UNSETTLED, Wake, canonical_cwd,
    };
    use crate::loading_screen::LoadProgress;
    #[cfg(unix)]
    use crate::test_host::{
        capped, joined_opener_on, opener_hosted, runtime_workflow, serving_host,
    };
    use crate::test_host::{
        runtime_cancels, runtime_events, runtime_history, runtime_learner, runtime_queue,
        runtime_stored_history,
    };
    use crate::{AppSession, SessionTab};

    const EARLIER_TITLE: &str = "earlier controller";
    const LOCAL_TITLE: &str = "local controller";
    const LATER_TITLE: &str = "later controller";
    const PREVIOUS_PROFILE: &str = "previous";
    #[cfg(unix)]
    const MOVE_NOT_TAKEN: &str =
        "the session must take up a move its tab made wherever the session runs";
    const INPUT_TEXT: &str = "prepared input";
    const UNKNOWN_CALL_ID: &str = "call-missing";
    const INPUT_PREAMBLE: &str = "existing preamble";
    const SHELL_RESULT: &str = "shell result";
    /// Only catches a hang, with the caller's location. Each step persists the session, so on a
    /// disk busy with other builds' fsyncs one takes many seconds while nothing is wrong.
    const REPLY_DEADLINE: Duration = Duration::from_secs(60);
    const REMOTE_TARGET: &str = "the rebind target is a remote one";
    const STEP_NEVER_LANDED: &str = "the tab's step never landed";
    const QUEUE_DISAGREED: &str = "the tab never showed the queue its session's runtime holds";
    const RAN_DURING_RESTORE: &str =
        "a controller's prompt must queue and wait while the tab's own restore holds the turn";
    const NEVER_RAN_AFTER_RESTORE: &str = "a prompt queued during a restore never ran after it";
    const RESTORE_STALLED: &str = "a restore must not wait on the change service";
    const RESTORE_UNANSWERED: &str = "the restore answered before its step landed";
    const RESTORE_HELD_AMISS: &str = "a tab's session must be held from its next turn by \
        the restore its runtime runs for the tab, and by no hold the tab took itself";
    const PREVIEW_KEPT: &str = "a runtime closed with a file revert previewed must let it go";
    const PENDING_UNHEARD: &str = "a tab's restore must move the revert cell the host's pump \
         watched before it, and keep that cell";
    const TAB_STORED_GRANT_ROW: &str =
        "a tab stored the row of a session its runtime writes to publish its permissions";
    const PUBLISH_WAITED: &str =
        "a tab waited on its thread to publish permissions its runtime publishes";
    const TAB_WROTE_AT_OPEN: &str =
        "a tab opened on a session its runtime writes wrote the session itself";
    const TAB_SAVED_AT_RETIRE: &str =
        "a tab moving on from a session its runtime writes saved the session itself";
    const TAB_SAVED_AT_EXIT: &str =
        "a tab exiting for a relocation saved a session its runtime writes itself";
    const CD_NOT_STORED: &str = "a session a local cd moved must be stored where it moved";
    const PICK_NOT_STORED: &str =
        "a session must reopen on the model and reasoning its tab picked, run or not";
    const DRAFT_NOT_STORED: &str =
        "the save a workspace change waits on must store the tab's draft";
    const TAB_SAVED_ITSELF: &str =
        "a workspace change saved a session its runtime writes through the tab's own writer";
    const TURN_TAKEN_WHILE_STORING: &str =
        "a tab let its next turn go while a workspace change waited on its save";
    const TAB_SAVES_NEVER_LANDED: &str = "the saves a workspace change waits on never landed";
    const SAVE_DID_NOT_FAIL: &str = "a save of a session deleted under the writer succeeded";
    const FAILING_SAVE_RELOCATED: &str =
        "a workspace change went on while a session save kept failing";
    const UNASKED_SAVES_KEPT: &str =
        "tab saves no workspace change waits on any more kept holding the tabs' turns";
    const SAVE_POLL: Duration = Duration::from_millis(20);
    const TAB_HOLDS_A_RECORD_WRITER: &str =
        "a tab whose runtime writes its session must hold no writer for that record";
    const TAB_WROTE_ITS_RECORD: &str = "a tab wrote the record of a session its runtime writes";
    const GUARDED_DRAFT: &str = "draft only the runtime saves";
    const TAB_STORED_RESTORE: &str =
        "a tab stored a restore that the runtime writing its session already stored";
    const TAB_RELOADED_RESTORE: &str =
        "a tab moved its runtime to a conversation that runtime had restored itself";
    #[cfg(unix)]
    const REMOVED_ROOT: &str = "/projects/removed";
    #[cfg(unix)]
    const DEPARTURE_UNSAVED: &str = "the save of a tab being taken away never landed";
    #[cfg(unix)]
    const NEVER_AGREED: &str = "a tab leaving its worktree never agreed";
    #[cfg(unix)]
    const NEVER_HANDED_BACK: &str = "the tab's runtime never handed the removal back to the loop";
    #[cfg(unix)]
    const BLOCKED_STORE: &str = "not-a-directory";
    #[cfg(unix)]
    const RESTART_UNSAID: &str =
        "a failed /clear must say on screen whether the session that stays restarted its work";
    #[cfg(unix)]
    const ASIDE_NEVER_STARTED: &str = "the tab never heard the side question it asked start";
    #[cfg(unix)]
    const ASIDE_NOT_SHOWN: &str = "the side question the tab asked has no window";
    #[cfg(unix)]
    const ASKED_ELSEWHERE: &str = "a side question the tab asked showed as asked elsewhere";
    #[cfg(unix)]
    const LEFT_MID_STEP: &str = "a tab was taken away while its step was pending";
    const CD_STALLED: &str = "a remote cd must not wait on the session's runtime";
    #[cfg(unix)]
    const NEVER_LEFT: &str = "a tab whose step landed was never taken away";
    const LIVE_TASK: &str = "live-task";
    const REMOTE_PLATFORM: &str = "linux";
    const REMOTE_BINDING: &str = "tab";
    const OTHER_TASK: &str = "other-task";
    const NO_RETRY_WAKE: &str = "task retry did not wake the pending wait";
    const LEARNER_PROJECT: &str = "controlled-project";
    const NO_LEARNER_SLOT: &str = "the tab reads no learner slot of its session";
    const MCP_SERVER: &str = "controlled-server";
    const REMOTE_PROMPT: &str = "remote queue prompt";
    const LOCAL_PROMPT: &str = "native queue prompt";
    const EDITED_PROMPT: &str = "edited queue prompt";
    const EXPECTED_QUEUED: &str = "prompt did not enter the visible queue";
    const KILL_STALLED: &str = "a native kill must not wait on the task runtime's gate";
    const KILL_REFUSAL_SHOWN: &str = "a kill the task runtime refused must still be flashed";
    const SETTLED_STATE: &str = "succeeded";
    const SETTLED_MODE: &str = "build";
    const NO_TITLE_ANNOUNCED: &str = "the session's runtime never announced the title";
    const GOAL_CONDITION: &str = "verify the migration";
    const PREVIOUS_GOAL: &str = "finish the current work";
    const EXPECTED_GOAL_KICKOFF: &str = "the admitted goal did not enqueue its kickoff";
    const NEXT_DIRECTORY: &str = "nested";
    const HISTORY_REPLY: &str = "previous reply";
    const FORK_COMMAND: &str = "/fork";
    const REMOTE_FORK_CWD: &str = "src";
    const DOCUMENT_NAME: &str = "queued.pdf";
    const DOCUMENT_DATA: &str = "JVBERi0=";
    const MCP_PROMPT: &str = "test:queued";
    const EXPECTED_MESSAGE: &str = "queued input was not delivered";
    const CONTROLLED_MODEL: &str = "ollama/controlled-model";
    const REASONING_MODEL: &str = "anthropic/claude-opus-5";
    const LEFT_ON_MODEL: &str = "anthropic/claude-left-on";
    const SELECTED_THINKING: &str = "high";
    const MODEL_CONTROL_CHILD: &str = "CAUDRA_TEST_UNFOCUSED_MODEL_CONTROL";
    const MODEL_CONTROL_TEST: &str = "event_loop::control::tests::a_controller_changes_the_unfocused_session_not_the_native_composer";
    const LOCAL_MODEL_HOST: &str = "http://127.0.0.1:1";
    const LIMIT_TEST_CHARACTER: &str = "x";
    const PREVIOUS_RUN: u64 = 7;
    const CURRENT_RUN: u64 = 8;
    const NO_REPLACEMENT: &str = "expected a replacement session";
    const VACATED_ROOT: &str = "/projects/removed";
    const NO_REASONING_SENT: &str = "the prompted run never reached the provider";
    const PROMPT_SHOWN_ONCE: &str = "a prompt the tab sends shows once in its chat";
    const IDLE_SWITCH_REACHED_RUN: &str = "a main switch made while idle reached the next run";
    const NO_RUN_STARTED: &str = "the tab's runtime never started the run";
    const PLAN_FILE: &str = "plan.md";
    const NEXT_RUN_ISSUED: &str =
        "a tab's Esc issued the run after the one it stopped to other controllers";
    const NO_SELECTION_ANNOUNCED: &str = "the session's runtime never announced the selection";
    const EVENT_POLL: Duration = Duration::from_millis(10);

    /// A removal asking the session to leave, which `leave` then tells to
    /// go or stay.
    fn vacate(leave: Leave) -> impl FnOnce(ControlReply<()>) -> SessionCommand {
        move |reply| SessionCommand::Vacate {
            root: PathBuf::from(VACATED_ROOT),
            destination: None,
            deadline: Instant::now() + CLOSING_WITHIN,
            leave,
            reply,
        }
    }

    /// A removal finding the session at work answers busy and fences
    /// nothing, so no save starts and a prompt is still admitted.
    #[test]
    fn a_removal_while_the_session_works_is_busy_and_fences_nothing() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.status = Status::Streaming;
        let (_order, leave) = Leave::pair();

        let refused = runtime.control(vacate(leave), &ctx);

        let id = runtime.id();
        assert!(
            matches!(refused, Err(ControlError::Busy { session_id }) if session_id == id),
            "{refused:?}"
        );
        assert!(runtime.vacating.is_none());
        assert_eq!(runtime.app.check_run_admission(), Ok(()));
        runtime.handles.cancel();
    }

    /// A session leaving for a removal refuses a prompt typed here, a
    /// controller's work, a `/new`, and a second removal, and answers the
    /// first only once the loop finds its save stored.
    #[test]
    fn a_session_leaving_for_a_removal_refuses_prompts_and_a_second_removal() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (reply, first) = ControlReply::channel();
        let (_order, leave) = Leave::pair();
        runtime.start_own(vacate(leave)(reply), &ctx);
        let run_id = runtime.app.run_id;
        let (_second_order, second_leave) = Leave::pair();

        let second = runtime.control(vacate(second_leave), &ctx);
        let compact = runtime.control(|reply| SessionCommand::Compact { reply }, &ctx);
        runtime.app.input_box.set_input(LOCAL_PROMPT.into());
        let actions = runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));

        assert!(
            matches!(second, Err(ControlError::BeingRemoved)),
            "{second:?}"
        );
        assert!(
            matches!(compact, Err(ControlError::BeingRemoved)),
            "{compact:?}"
        );
        assert!(actions.is_empty());
        assert_eq!(runtime.app.run_id, run_id);
        assert_eq!(runtime.app.status, Status::Idle);
        assert_eq!(runtime.app.check_run_admission(), Err(BEING_REMOVED.into()));
        assert_eq!(
            runtime.app.prepare_session_reset().err(),
            Some(BEING_REMOVED.into())
        );
        assert!(matches!(first.try_recv(), Err(TryRecvError::Empty)));
        runtime.handles.cancel();
    }

    /// A transition ends the run it finds and every id before its boundary,
    /// in place or on the fresh runtime of the session taking the tab, so
    /// a cancel naming one of them arriving after it stops nothing.
    #[test_case(false; "same_session")]
    #[test_case(true; "next_session")]
    fn a_cancel_naming_a_run_before_the_boundary_is_stale(next_session: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.run_id = PREVIOUS_RUN;
        let previous = runtime.handles.cancels.arm(PREVIOUS_RUN);
        let boundary = if next_session {
            let Some(Action::NewSession(lease)) = runtime
                .replace_session(&ctx, App::prepare_session_reset, App::commit_session_reset)
                .unwrap()
                .pop()
            else {
                panic!("{NO_REPLACEMENT}");
            };
            runtime.start_new_session(lease, &ctx);
            runtime.finish_step(&ctx).unwrap();
            runtime.app.agent_first_run_id
        } else {
            runtime
                .control(
                    |reply| SessionCommand::Transition {
                        transition: Transition::Restore {
                            history: Vec::new(),
                            rewrite_generation: 0,
                            model: None,
                        },
                        reply,
                    },
                    &ctx,
                )
                .unwrap()
                .boundary_run_id
        };
        assert!(previous.token().is_cancelled());
        drop(previous);
        assert_eq!(boundary, PREVIOUS_RUN + 1);
        assert_eq!(runtime.app.run_id, boundary);
        let stale = CancelOutcome::Stale { current: None };
        assert_eq!(
            runtime
                .handles
                .cancels
                .cancel(CancelTarget::Run(PREVIOUS_RUN)),
            stale
        );
        assert_eq!(
            runtime
                .control(
                    |reply| SessionCommand::CancelRun {
                        target: CancelTarget::Run(PREVIOUS_RUN),
                        reply,
                    },
                    &ctx,
                )
                .unwrap(),
            stale
        );
        runtime.handles.cancel();
    }

    /// A next session refused by a check, as one is while a revert cancels
    /// the run, leaves the session running on its runtime: no boundary
    /// opens and its run stays live.
    #[test_case(false; "fresh_session")]
    #[test_case(true; "plan_session")]
    fn a_refused_next_session_leaves_the_session_running(plan: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.run_id = CURRENT_RUN;
        runtime.app.cancelling_run = Some(CURRENT_RUN);
        let first_run = runtime.app.agent_first_run_id;
        let live = runtime.handles.cancels.arm(CURRENT_RUN);

        let refused = if plan {
            runtime.replace_session(&ctx, App::prepare_plan_reset, App::commit_plan_reset)
        } else {
            runtime.replace_session(&ctx, App::prepare_session_reset, App::commit_session_reset)
        };

        assert_eq!(refused.err().as_deref(), Some(REVERT_BUSY_MSG));
        assert!(!live.token().is_cancelled());
        assert_eq!(runtime.app.agent_first_run_id, first_run);
        drop(live);
        runtime.handles.cancel();
    }

    /// A cancel of the current run during a native drain reaches the draining run, as the
    /// session's runtime answers it. The id the drain moves its kept queue to has not started,
    /// so a cancel naming it waits for that run.
    #[test_case(CancelTarget::Current, CancelOutcome::Cancelled { run_id: PREVIOUS_RUN }, true, false; "current_is_the_draining_run")]
    #[test_case(CancelTarget::Run(CURRENT_RUN), CancelOutcome::NotIssued, false, false; "named_run_starts_cancelled")]
    fn a_cancel_during_a_native_drain_reaches_the_run_it_names(
        target: CancelTarget,
        expected: CancelOutcome,
        draining_cancelled: bool,
        next_cancelled: bool,
    ) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let cancels = runtime_cancels(&runtime.handles);
        let draining = cancels.arm(PREVIOUS_RUN);
        runtime.app.run_id = CURRENT_RUN;
        runtime.app.status = Status::Streaming;
        runtime.app.cancelling_run = Some(PREVIOUS_RUN);
        assert_eq!(
            runtime
                .control(|reply| SessionCommand::CancelRun { target, reply }, &ctx)
                .unwrap(),
            expected
        );
        assert_eq!(draining.token().is_cancelled(), draining_cancelled);
        drop(draining);
        let next = cancels.arm(CURRENT_RUN);
        assert_eq!(next.token().is_cancelled(), next_cancelled);
        runtime.handles.cancel();
    }

    /// A tab's Esc numbers its next run after the one it stops, and leaves that id unissued
    /// until the run starts, so another controller's cancel naming it is refused.
    #[test]
    fn a_tabs_esc_never_issues_its_next_run_to_other_controllers() {
        let (mut runtime, ctx, _script) = running_runtime();
        let stopped = runtime.handles.cancels.current().expect(NO_RUN_STARTED);
        for action in runtime.app.handle_cancel() {
            if let Action::CancelAgent { run_id } = action {
                runtime.cancel_run(run_id);
            }
        }
        assert!(runtime.app.run_id > stopped, "{NEXT_RUN_ISSUED}");

        let outcome = runtime
            .control(
                |reply| SessionCommand::CancelRun {
                    target: CancelTarget::Run(stopped + 1),
                    reply,
                },
                &ctx,
            )
            .unwrap();

        assert_eq!(outcome, CancelOutcome::NotIssued, "{NEXT_RUN_ISSUED}");
        runtime.handles.cancel();
    }

    #[test]
    fn a_controller_changes_the_unfocused_session_not_the_native_composer() {
        if env::var_os(MODEL_CONTROL_CHILD).is_none() {
            let config = TempDir::new().unwrap();
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", MODEL_CONTROL_TEST, "--nocapture"])
                .env(MODEL_CONTROL_CHILD, "1")
                .env("OLLAMA_HOST", LOCAL_MODEL_HOST)
                .env("XDG_CONFIG_HOME", config.path())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            return;
        }
        let (focused, ctx) = idle_runtime_with_context();
        let other = ctx
            .spawn_fresh_runtime(&focused.app.state.session, None)
            .unwrap();
        let mut sessions = vec![focused, other];
        let focused_control = ConversationControl::default();
        let other_control = ConversationControl::default();
        sessions[0].app.main_control = Some(focused_control.clone());
        sessions[1].app.main_control = Some(other_control.clone());
        for runtime in &mut sessions {
            runtime.app.status = Status::Streaming;
        }
        sessions[1].app.state.mode = Mode::Plan;
        sessions[0].handle_native_input(Msg::Paste(LOCAL_PROMPT.into()));
        let focused_model = sessions[0].app.model_state();
        let selected = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        }
        .apply_own(1, |reply| SessionCommand::SetModel {
            spec: CONTROLLED_MODEL.into(),
            reply,
        })
        .unwrap();

        assert_eq!(selected.model.spec(), CONTROLLED_MODEL);
        assert_eq!(selected.thinking, sessions[1].app.state.thinking);
        assert_eq!(selected.fast, sessions[1].app.state.fast);
        assert_eq!(sessions[0].app.model_state(), focused_model);
        assert_eq!(sessions[0].app.input_box.buffer.value(), LOCAL_PROMPT);
        assert_eq!(
            sessions[1].handles.model_slot.load().model.spec(),
            CONTROLLED_MODEL
        );
        assert_ne!(
            sessions[0].handles.model_slot.load().model.spec(),
            CONTROLLED_MODEL
        );
        assert_ne!(ctx.model_slot.load().model.spec(), CONTROLLED_MODEL);
        prefs::flushed().recv().unwrap();
        assert_eq!(
            caudra_storage::model::read_model(&ctx.storage, StoredMode::Plan).as_deref(),
            Some(CONTROLLED_MODEL)
        );
        assert!(!focused_control.live.is_pending());
        assert!(other_control.live.is_pending());
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    #[test]
    fn model_control_refusal_leaves_selection_and_shared_slot_unchanged() {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        ctx.model_policy = Arc::new(ModelPolicy::new(&[], &[CONTROLLED_MODEL.into()]).unwrap());
        let before = runtime.app.model_state();
        let slot = ctx.model_slot.load_full();
        let error = runtime
            .own(
                |reply| SessionCommand::SetModel {
                    spec: CONTROLLED_MODEL.into(),
                    reply,
                },
                &ctx,
            )
            .err()
            .unwrap();
        assert!(matches!(
            error,
            ControlError::Failed(reason) if reason == format!(
                "{}: {CONTROLLED_MODEL}",
                crate::event_loop::MODEL_POLICY_ERR
            )
        ));
        assert_eq!(runtime.app.model_state(), before);
        assert!(Arc::ptr_eq(&ctx.model_slot.load_full(), &slot));
        runtime.handles.cancel();
    }

    #[test_case(false; "local_plan")]
    #[test_case(true; "remote_document")]
    fn mode_control_resolves_and_reuses_the_owners_plan_without_cancelling(remote: bool) {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        runtime.app.state.mode = Mode::Build;
        runtime.app.state.plan = PlanState::None;
        if remote {
            // The session's runtime picks the plan, so the tab opens it on the workspace and the
            // documents it keeps plans in.
            ctx.local_documents = Some(Arc::new(LocalDocumentStore::remote(
                runtime.app.storage.clone(),
                remote_workspace_session().binding(),
            )));
            remote_rebind_target(&mut runtime, &mut ctx);
        }
        runtime.app.status = Status::Streaming;
        let run = runtime.app.run_id;
        let execution = runtime.app.execution_agent_mode();
        let ModeSelected { mode, .. } = runtime
            .own(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();
        assert_eq!(mode, runtime.app.agent_mode());
        assert_eq!(matches!(mode, AgentMode::RemotePlan(_)), remote);
        assert_eq!(matches!(mode, AgentMode::Plan(_)), !remote);
        assert_eq!(runtime.app.execution_agent_mode(), execution);
        assert_eq!(runtime.app.run_id, run);
        assert!(runtime.app.cancelling_run.is_none());
        assert_eq!(runtime.app.status, Status::Streaming);
        let plan = runtime.app.state.plan.target();
        let ModeSelected { mode: build, .. } = runtime
            .own(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Build,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();
        assert_eq!(build, AgentMode::Build);
        assert_eq!(runtime.app.state.plan.target(), plan);
        let ModeSelected { mode: again, .. } = runtime
            .own(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();
        assert_eq!(again, mode);
        runtime.handles.cancel();
    }

    #[test_case(false; "supported_model")]
    #[test_case(true; "unsupported_model")]
    fn reasoning_controls_use_native_validation_and_persistence(unsupported: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let model = Model::from_spec(if unsupported {
            CONTROLLED_MODEL
        } else {
            REASONING_MODEL
        })
        .unwrap();
        runtime.app.update_model(&model);
        runtime.app.state.thinking = ThinkingConfig::Off;
        runtime.commit_selection();
        let thinking = runtime.control(
            |reply| SessionCommand::SetThinking {
                thinking: SELECTED_THINKING.into(),
                reply,
            },
            &ctx,
        );
        let fast = runtime.control(|reply| SessionCommand::SetFast { fast: true, reply }, &ctx);
        if unsupported {
            assert!(matches!(
                thinking,
                Err(ControlError::Failed(reason)) if reason == THINKING_UNSUPPORTED_MSG
            ));
            assert!(
                matches!(fast, Err(ControlError::Failed(reason)) if reason == FAST_UNSUPPORTED_MSG)
            );
            assert_eq!(runtime.app.state.thinking, ThinkingConfig::Off);
            assert!(!runtime.app.state.fast);
        } else {
            let expected = ThinkingConfig::Effort(SELECTED_THINKING.into());
            assert_eq!(thinking.unwrap(), expected);
            runtime.follow_until(|app| app.state.thinking == expected);
            prefs::flushed().recv().unwrap();
            assert_eq!(
                caudra_storage::thinking::read(&runtime.app.storage, REASONING_MODEL),
                Some(expected.into())
            );
            assert!(matches!(fast, Ok(())));
            runtime.follow_until(|app| app.state.fast);
        }
        runtime.handles.cancel();
    }

    /// The holder outlasts every busy timeout a pick would wait out on the
    /// screen's thread, and lets go only once the pick returned or the
    /// deadline passed. The preferences live in a state dir of their own,
    /// which the session's writer never holds open.
    #[test]
    fn a_pick_never_waits_on_the_state_database() {
        const PICK_STALLED: &str = "a pick must not wait on the state database";
        let (mut runtime, ctx) = idle_runtime_with_context();
        let tmp = private_tempdir();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        runtime.app.prefs = Prefs::shared(&storage);
        let holder = state::hold_alone(&storage).unwrap();
        let (picked, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(REPLY_DEADLINE).is_err();
            drop(holder);
            stalled
        });

        runtime
            .change_model_with(REASONING_MODEL, App::select_model, &ctx)
            .unwrap();
        runtime.app.set_thinking(SELECTED_THINKING).unwrap();
        runtime.app.toggle_favorite_model(REASONING_MODEL);
        let _ = picked.send(());

        assert!(!watchdog.join().unwrap(), "{PICK_STALLED}");
        prefs::flushed().recv().unwrap();
        assert_eq!(
            model::read_model(&storage, runtime.app.state.mode.into()).as_deref(),
            Some(REASONING_MODEL)
        );
        assert_eq!(model::read_recents(&storage), [REASONING_MODEL]);
        assert_eq!(
            thinking::read(&storage, REASONING_MODEL),
            Some(StoredThinking::Effort {
                level: SELECTED_THINKING.into()
            })
        );
        assert_eq!(model::read_favorites(&storage), [REASONING_MODEL]);
        runtime.handles.cancel();
    }

    /// Reports the reasoning each request asked for, and answers it at once unless `hold`.
    struct ReasoningRecorder {
        requests: flume::Sender<(ThinkingConfig, bool)>,
        hold: bool,
    }

    impl Provider for ReasoningRecorder {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a serde_json::Value,
            _: &'a flume::Sender<ProviderEvent>,
            opts: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                self.requests
                    .send((opts.thinking, opts.fast))
                    .map_err(|_| AgentError::Channel)?;
                if self.hold {
                    future::pending::<()>().await;
                }
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: HISTORY_REPLY.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// A tab on the reasoning model, and the reasoning each request of its session asked for.
    fn reasoning_runtime(
        hold: bool,
    ) -> (
        SessionRuntime,
        SpawnCtx,
        flume::Receiver<(ThinkingConfig, bool)>,
    ) {
        let (requests, sent) = flume::unbounded();
        let model = Model::from_spec(REASONING_MODEL).unwrap();
        let slot = Arc::new(ModelSlot {
            model: model.clone(),
            provider: Arc::new(ReasoningRecorder { requests, hold }),
            home: None,
        });
        let (mut runtime, ctx) =
            idle_runtime_configured(|ctx| ctx.model_slot.store(Arc::clone(&slot)));
        runtime.handles.effective_model_slot.store(slot);
        runtime.app.update_model(&model);
        (runtime, ctx, sent)
    }

    /// Sends `text` as the user does from the composer of an idle tab.
    fn send_from_composer(runtime: &mut SessionRuntime, ctx: &SpawnCtx, text: &str) {
        runtime.app.status = Status::Idle;
        runtime.handle_native_input(Msg::Paste(text.into()));
        let actions = runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));
        let Some(Action::SendMessage(input)) = actions.into_iter().next() else {
            panic!("{EXPECTED_MESSAGE}");
        };
        runtime
            .control(|reply| SessionCommand::SendInput { input, reply }, ctx)
            .unwrap();
    }

    #[test]
    fn a_prompt_the_tab_sends_shows_once_in_its_chat() {
        let (mut runtime, ctx, sent) = reasoning_runtime(false);
        runtime.app.status = Status::Idle;
        runtime.handle_native_input(Msg::Paste(LOCAL_PROMPT.into()));
        let actions = runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));
        let Some(Action::SendMessage(input)) = actions.into_iter().next() else {
            panic!("{EXPECTED_MESSAGE}");
        };
        let (reply, answer) = ControlReply::channel();
        runtime.apply_own_command(SessionCommand::SendInput { input, reply }, &ctx);
        answer.recv_timeout(REPLY_DEADLINE).unwrap().unwrap();
        sent.recv_timeout(REPLY_DEADLINE).expect(NO_REASONING_SENT);
        loop {
            let envelope = runtime
                .handles
                .agent_rx
                .recv_timeout(REPLY_DEADLINE)
                .unwrap();
            let drained = envelope.run_id == runtime.app.run_id
                && matches!(envelope.event, AgentEvent::QueueDrained);
            runtime.handle_agent(Box::new(envelope));
            if drained {
                break;
            }
        }

        let chat = &runtime.app.chats[0];
        let shown = (0..chat.message_count())
            .filter_map(|index| chat.message_at(index))
            .filter(|message| message.text == LOCAL_PROMPT)
            .count();
        assert_eq!(shown, 1, "{PROMPT_SHOWN_ONCE}");
        runtime.handles.cancel();
    }

    #[test]
    fn the_reasoning_a_tab_selects_reaches_the_run_it_prompts() {
        let (mut runtime, ctx, sent) = reasoning_runtime(false);
        runtime.commit_selection();
        let thinking = runtime
            .control(
                |reply| SessionCommand::SetThinking {
                    thinking: SELECTED_THINKING.into(),
                    reply,
                },
                &ctx,
            )
            .unwrap();
        runtime
            .control(|reply| SessionCommand::SetFast { fast: true, reply }, &ctx)
            .unwrap();

        send_from_composer(&mut runtime, &ctx, LOCAL_PROMPT);

        assert_eq!(
            sent.recv_timeout(REPLY_DEADLINE).expect(NO_REASONING_SENT),
            (thinking, true)
        );
        runtime.handles.cancel();
    }

    #[test]
    fn a_selection_lands_in_the_runtime_while_its_run_holds_the_turn() {
        let (mut runtime, ctx, sent) = reasoning_runtime(true);
        send_from_composer(&mut runtime, &ctx, LOCAL_PROMPT);
        sent.recv_timeout(REPLY_DEADLINE).expect(NO_REASONING_SENT);
        let watcher = runtime.handles.events.subscribe();

        runtime
            .control(
                |reply| SessionCommand::SetThinking {
                    thinking: SELECTED_THINKING.into(),
                    reply,
                },
                &ctx,
            )
            .unwrap();

        smol::block_on(future::race(
            async {
                loop {
                    if let SessionEvent::Envelope(event) = watcher.recv_event_async().await.unwrap()
                        && let AgentEvent::SessionState(change) = &event.envelope.event
                        && let SessionStateChange::Selection(selection) = &**change
                        && selection.thinking.as_deref() == Some(SELECTED_THINKING)
                    {
                        return;
                    }
                }
            },
            async {
                Timer::after(REPLY_DEADLINE).await;
                panic!("{NO_SELECTION_ANNOUNCED}");
            },
        ));
        runtime.handles.cancel();
    }

    #[test]
    fn the_app_follows_the_selection_its_runtime_announces() {
        let (mut runtime, _ctx) = idle_runtime_with_context();
        assert_ne!(runtime.app.session_selection.model, REASONING_MODEL);
        runtime
            .app
            .update_model(&Model::from_spec(REASONING_MODEL).unwrap());
        runtime
            .app
            .usage_slot
            .store(Some(Arc::new(UsageFetchState::Loading { last: None })));

        runtime.commit_selection();
        smol::block_on(future::race(
            async {
                while runtime.app.session_selection.model != REASONING_MODEL {
                    match runtime.handles.agent_rx.try_recv() {
                        Ok(envelope) => drop(runtime.handle_agent(Box::new(envelope))),
                        Err(_) => drop(Timer::after(EVENT_POLL).await),
                    }
                }
            },
            async {
                Timer::after(REPLY_DEADLINE).await;
                panic!("{NO_SELECTION_ANNOUNCED}");
            },
        ));

        assert!(runtime.app.usage_slot.load().is_none());
        runtime.handles.cancel();
    }

    const PICK_NOT_SHOWN: &str = "a tab shows the pick another controller made, and keeps it";
    const PICKED_BUDGET: u32 = 3_000;
    const OWN_PICK_REWRITTEN: &str = "a pick the tab made stays as the tab made it";
    const PICK_COMMITTED_BACK: &str = "a tab never commits back a pick it took from its session";

    /// Reads the session's events as the tab does, each followed by the commit every App update
    /// ends with, until `done`.
    fn follow_until(
        runtime: &mut SessionRuntime,
        done: impl Fn(&SessionRuntime) -> bool,
        failure: &str,
    ) {
        smol::block_on(future::race(
            async {
                while !done(runtime) {
                    match runtime.handles.agent_rx.try_recv() {
                        Ok(envelope) => {
                            drop(runtime.handle_agent(Box::new(envelope)));
                            runtime.commit_selection();
                        }
                        Err(_) => drop(Timer::after(EVENT_POLL).await),
                    }
                }
            },
            async {
                Timer::after(REPLY_DEADLINE).await;
                panic!("{failure}");
            },
        ));
    }

    /// Returns once the session's runtime handled every command the tab sent before.
    fn settle(runtime: &SessionRuntime) {
        let (reply, answer) = ControlReply::channel();
        runtime
            .handles
            .forward(SessionCommand::SetFast { fast: false, reply });
        answer.recv_timeout(REPLY_DEADLINE).unwrap().unwrap();
    }

    #[test]
    fn the_tab_shows_the_pick_another_controller_made() {
        let (mut runtime, _ctx, _sent) = reasoning_runtime(false);
        runtime.commit_selection();
        let (reply, answer) = ControlReply::channel();
        runtime.handles.forward(SessionCommand::SetThinking {
            thinking: SELECTED_THINKING.into(),
            reply,
        });
        answer.recv_timeout(REPLY_DEADLINE).unwrap().unwrap();

        follow_until(
            &mut runtime,
            |runtime| runtime.app.session_selection.thinking.as_deref() == Some(SELECTED_THINKING),
            NO_SELECTION_ANNOUNCED,
        );
        settle(&runtime);

        assert_eq!(
            runtime.app.state.thinking,
            ThinkingConfig::Effort(SELECTED_THINKING.into()),
            "{PICK_NOT_SHOWN}"
        );
        assert_eq!(
            runtime
                .handles
                .events
                .snapshot()
                .state
                .selection
                .thinking
                .as_deref(),
            Some(SELECTED_THINKING),
            "{PICK_NOT_SHOWN}"
        );
        runtime.handles.cancel();
    }

    /// The session announces the tab's own pick snapped to its model, which leaves the pick
    /// as the tab made it.
    #[test]
    fn a_pick_the_tab_made_stays_as_the_tab_made_it() {
        let (mut runtime, _ctx, _sent) = reasoning_runtime(false);
        runtime.app.state.thinking = ThinkingConfig::Budget(PICKED_BUDGET);
        let snapped = runtime
            .app
            .state
            .thinking
            .label_for(&runtime.app.state.model);
        runtime.commit_selection();

        follow_until(
            &mut runtime,
            |runtime| runtime.app.session_selection.thinking == snapped,
            NO_SELECTION_ANNOUNCED,
        );

        assert_eq!(
            runtime.app.state.thinking,
            ThinkingConfig::Budget(PICKED_BUDGET),
            "{OWN_PICK_REWRITTEN}"
        );
        runtime.handles.cancel();
    }

    /// The session announces a pick of the tab's own after the tab moved on from it, when the
    /// tab picks twice in a row. Committing it back would start the two picks over.
    #[test]
    fn a_pick_the_tab_takes_from_its_session_is_never_committed_back() {
        let (mut runtime, _ctx, _sent) = reasoning_runtime(false);
        runtime.commit_selection();
        follow_until(
            &mut runtime,
            |runtime| runtime.app.session_selection.model == REASONING_MODEL,
            NO_SELECTION_ANNOUNCED,
        );
        let mut earlier = runtime.app.session_selection.clone();
        assert_ne!(earlier.thinking.as_deref(), Some(SELECTED_THINKING));
        earlier.thinking = Some(SELECTED_THINKING.into());
        let announced = runtime.handles.events.subscribe();

        drop(runtime.handle_agent(Box::new(Envelope {
            event: AgentEvent::SessionState(Box::new(SessionStateChange::Selection(earlier))),
            subagent: None,
            run_id: runtime.app.run_id,
            workflow: None,
            task: None,
        })));
        runtime.commit_selection();
        settle(&runtime);

        let mut echoed = 0;
        while let Ok(envelope) = announced.try_recv() {
            if let AgentEvent::SessionState(change) = &envelope.event
                && let SessionStateChange::Selection(_) = &**change
            {
                echoed += 1;
            }
        }
        assert_eq!(echoed, 0, "{PICK_COMMITTED_BACK}");
        runtime.handles.cancel();
    }

    #[test]
    fn title_control_keeps_oversize_refusal_typed_and_leaves_title_unchanged() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let before = runtime.app.state.session.title.clone();
        let result = runtime.control(
            |reply| SessionCommand::SetTitle {
                title: LIMIT_TEST_CHARACTER.repeat(MAX_TITLE_BYTES + 1),
                reply,
            },
            &ctx,
        );
        assert!(matches!(
            result,
            Err(ControlError::Title(TitleError::TooLong))
        ));
        assert_eq!(runtime.app.state.session.title, before);
        runtime.handles.cancel();
    }

    #[test]
    fn title_control_names_the_session_through_its_runtime() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let watcher = runtime.handles.events.subscribe();
        runtime
            .control(
                |reply| SessionCommand::SetTitle {
                    title: format!(" {}\n", LOCAL_TITLE.replace(' ', "  ")),
                    reply,
                },
                &ctx,
            )
            .unwrap();
        runtime.follow_until(|app| app.state.session.title == LOCAL_TITLE);

        let announced = smol::block_on(future::race(
            async {
                loop {
                    if let SessionEvent::Envelope(event) = watcher.recv_event_async().await.unwrap()
                        && let AgentEvent::SessionState(change) = &event.envelope.event
                        && let SessionStateChange::Title { title } = &**change
                    {
                        return title.clone();
                    }
                }
            },
            async {
                Timer::after(REPLY_DEADLINE).await;
                panic!("{NO_TITLE_ANNOUNCED}");
            },
        ));
        assert_eq!(announced, LOCAL_TITLE);
        runtime.handles.cancel();
    }

    #[test_case(false; "empty")]
    #[test_case(true; "oversized")]
    fn guidance_control_keeps_validation_errors_typed(oversized: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let text = if oversized {
            LIMIT_TEST_CHARACTER.repeat(MAX_REQUEST_BYTES + 1)
        } else {
            String::new()
        };
        let result = runtime.control(
            |reply| SessionCommand::GuideTask {
                task_id: LIVE_TASK.into(),
                message: queued_message(&text),
                interrupt: false,
                reply,
            },
            &ctx,
        );
        if oversized {
            assert!(matches!(
                result,
                Err(ControlError::Guide(GuideError::TooLarge))
            ));
        } else {
            assert!(matches!(
                result,
                Err(ControlError::Guide(GuideError::Empty))
            ));
        }
        assert!(runtime.handles.queue.sender().is_empty());
        runtime.handles.cancel();
    }

    #[test_case(false; "no_prompt")]
    #[test_case(true; "unknown_prompt")]
    fn rewind_control_keeps_missing_prompt_errors_typed(named: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let message = named.then(MessageId::generate);
        let result = runtime.control(|reply| SessionCommand::Rewind { message, reply }, &ctx);
        if let Some(message) = message {
            assert!(
                matches!(result, Err(ControlError::Rewind(RewindError::UnknownPrompt(actual))) if actual == message)
            );
        } else {
            assert!(matches!(
                result,
                Err(ControlError::Rewind(RewindError::NoPrompt))
            ));
        }
        runtime.handles.cancel();
    }

    fn history_runtime() -> (SessionRuntime, SpawnCtx, Vec<HistoryItem>) {
        let items = crate::history_items(&[
            Message::user(INPUT_TEXT.into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: HISTORY_REPLY.into(),
                }],
                ..Default::default()
            },
            Message::user(LOCAL_PROMPT.into()),
        ]);
        let (runtime, ctx) = stored_runtime_prepared(|app, _| {
            app.state.session_mut().replace_messages(items.clone());
        });
        (runtime, ctx, items)
    }

    #[test]
    fn history_control_refuses_busy_workspace_sibling_without_partial_restore() {
        let (runtime, ctx, items) = history_runtime();
        let mut sessions = vec![runtime];
        sessions.push(idle_runtime_with_context().0);
        sessions[1].app.status = Status::Streaming;
        let blocker = sessions[1].id();
        let before = sessions[0].app.run_id;
        let mut controls = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        };
        let result = controls.apply_own(0, |reply| SessionCommand::Rewind {
            message: Some(items[2].group_id),
            reply,
        });
        assert!(matches!(
            result,
            Err(ControlError::Busy {
                session_id
            }) if session_id == blocker
        ));
        assert_eq!(sessions[0].app.state.session.messages(), items);
        assert!(sessions[0].app.state.session.meta.pending_revert.is_none());
        assert!(sessions[0].restore_transitions.is_empty());
        assert_eq!(sessions[0].app.run_id, before);
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    const RUNTIME_RESTORE_BESIDE_WORK: &str =
        "a restore a tab's runtime runs beside a working tab of its workspace is refused";
    const RUNTIME_RESTORE_UNHELD: &str =
        "a restore a tab's runtime runs holds its workspace's tabs until the runtime lets go";

    #[test]
    fn a_runtime_restore_beside_a_working_tab_is_refused() {
        let (runtime, ctx) = idle_runtime_with_context();
        let mut sessions = vec![runtime, idle_runtime_with_context().0];
        sessions[1].app.status = Status::Streaming;
        let restoring = sessions[0].id();
        let mut controls = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        };

        let (reply, answer) = flume::bounded(1);
        controls.hold_for_runtime_restore(restoring, reply);
        let held = answer.try_recv().ok().flatten().is_some();

        assert!(!held, "{RUNTIME_RESTORE_BESIDE_WORK}");
        assert!(!sessions[0].restoring(), "{RUNTIME_RESTORE_BESIDE_WORK}");
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    #[test]
    fn a_runtime_restore_holds_its_workspace_tabs_until_it_lets_go() {
        let (runtime, ctx) = idle_runtime_with_context();
        let mut sessions = vec![runtime, idle_runtime_with_context().0];
        let restoring = sessions[0].id();
        let mut controls = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        };

        let (reply, answer) = flume::bounded(1);
        controls.hold_for_runtime_restore(restoring, reply);
        let hold = answer
            .recv_timeout(REPLY_DEADLINE)
            .ok()
            .flatten()
            .expect(RUNTIME_RESTORE_UNHELD);
        let held = sessions[0].restoring();
        drop(hold);
        let released = matches!(
            ctx.restore_holds.received.try_recv(),
            Ok(RestoreHoldRequest::Released)
        );

        assert!(held, "{RUNTIME_RESTORE_UNHELD}");
        assert!(!sessions[0].restoring(), "{RUNTIME_RESTORE_UNHELD}");
        assert!(released, "{RUNTIME_RESTORE_UNHELD}");
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    #[test_case(false; "rewind")]
    #[test_case(true; "revert")]
    fn history_control_restores_and_unreverts_through_existing_respawn(revert: bool) {
        let (runtime, ctx, items) = history_runtime();
        let mut sessions = vec![runtime];
        let before = sessions[0].app.run_id;
        let mut controls = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        };
        let outcome = controls
            .apply_own(0, |reply| {
                if revert {
                    SessionCommand::Revert {
                        at: items[2].id.into(),
                        mode: RestoreMode::Conversation,
                        reply,
                    }
                } else {
                    SessionCommand::Rewind {
                        message: None,
                        reply,
                    }
                }
            })
            .unwrap()
            .outcome;
        if revert {
            assert_eq!(outcome, RestoreOutcome::Applied);
        } else {
            let RestoreOutcome::Rewound(prompt) = outcome else {
                panic!("expected rewound prompt");
            };
            assert_eq!(prompt.text, LOCAL_PROMPT);
        }
        assert_eq!(
            crate::active_session_history(&controls.sessions[0].app.state.session).unwrap(),
            items[..2]
        );
        assert_eq!(
            controls.sessions[0].app.input_box.buffer.value(),
            LOCAL_PROMPT
        );
        assert_eq!(controls.sessions[0].app.run_id, before + 1);
        assert!(matches!(
            controls
                .apply_own(0, |reply| SessionCommand::Unrevert { reply })
                .map(|restored| restored.outcome),
            Ok(RestoreOutcome::Applied)
        ));
        assert_eq!(
            crate::active_session_history(&controls.sessions[0].app.state.session).unwrap(),
            items
        );
        assert_eq!(controls.sessions[0].app.run_id, before + 2);
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    #[test_case(false; "controller")]
    #[test_case(true; "native_tab")]
    fn history_control_fork_returns_saved_child_draft_and_opens_native_tab(native: bool) {
        let (mut runtime, ctx, items) = history_runtime();
        runtime.app.status = Status::Streaming;
        let mut sessions = vec![runtime];
        let item_id = if native {
            let actions = sessions[0].app.update(Msg::Paste(FORK_COMMAND.into()));
            assert!(actions.is_empty());
            let actions = sessions[0].app.update(Msg::Key(key(KeyCode::Enter)));
            let [Action::RequestFork(item_id)] = actions.as_slice() else {
                panic!("expected native fork request");
            };
            *item_id
        } else {
            None
        };
        let forked = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        }
        .apply_own(0, |reply| SessionCommand::Fork {
            at: item_id.map(HistoryAnchor::from),
            into: None,
            reply,
        })
        .unwrap();
        assert_ne!(forked.session.id, sessions[0].id());
        assert_eq!(forked.session.messages(), &items[..2]);
        assert_eq!(forked.draft.as_ref().unwrap().text, LOCAL_PROMPT);
        assert!(forked.warning.is_none());
        let persisted =
            crate::load_app_session(forked.session.id, &sessions[0].app.storage).unwrap();
        assert_eq!(persisted.meta.input_draft.as_deref(), Some(LOCAL_PROMPT));
        assert_eq!(persisted.messages(), &items[..2]);
        if native {
            let id = forked.session.id;
            let child = ctx
                .spawn_runtime(
                    SessionTab {
                        session: forked.session,
                        lease: forked.lease,
                        link_private: false,
                        cursor: None,
                        stopping: None,
                    },
                    Vec::new(),
                    LoadProgress::SILENT,
                )
                .unwrap();
            assert_eq!(child.id(), id);
            assert_eq!(child.app.input_box.buffer.value(), LOCAL_PROMPT);
            child.handles.cancel();
        }
        assert_eq!(sessions[0].app.state.session.messages(), items);
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    enum Row {
        FirstPrompt,
        Reply,
        LastPrompt,
    }

    /// The anchor a web client names `row` of [`history_runtime`]'s conversation by.
    fn anchor_of(row: &Row, items: &[HistoryItem]) -> HistoryAnchor {
        match row {
            Row::FirstPrompt => HistoryAnchor::Prompt {
                message: items[0].group_id,
            },
            Row::Reply => HistoryAnchor::Reply {
                message: items[1].group_id,
            },
            Row::LastPrompt => HistoryAnchor::Prompt {
                message: items[2].group_id,
            },
        }
    }

    /// A controller's revert at an anchor keeps what the tab's own revert of that row keeps,
    /// and a prompt comes back to the composer.
    #[test_case(Row::FirstPrompt, 0, Some(INPUT_TEXT) ; "first_prompt")]
    #[test_case(Row::Reply, 2, None ; "reply")]
    #[test_case(Row::LastPrompt, 2, Some(LOCAL_PROMPT) ; "last_prompt")]
    fn history_control_reverts_at_the_anchor_a_controller_names(
        row: Row,
        kept: usize,
        draft: Option<&str>,
    ) {
        let (runtime, ctx, items) = history_runtime();
        let mut sessions = vec![runtime];
        let at = anchor_of(&row, &items);

        let outcome = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        }
        .apply_own(0, |reply| SessionCommand::Revert {
            at,
            mode: RestoreMode::Conversation,
            reply,
        })
        .unwrap()
        .outcome;

        assert_eq!(outcome, RestoreOutcome::Applied);
        assert_eq!(
            crate::active_session_history(&sessions[0].app.state.session).unwrap(),
            items[..kept]
        );
        if let Some(draft) = draft {
            assert_eq!(sessions[0].app.input_box.buffer.value(), draft);
        }
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    /// A controller's fork at an anchor holds what a revert there keeps, and drafts the prompt
    /// it stops short of.
    #[test_case(Row::Reply, None ; "reply")]
    #[test_case(Row::LastPrompt, Some(LOCAL_PROMPT) ; "last_prompt")]
    fn history_control_forks_at_the_anchor_a_controller_names(row: Row, draft: Option<&str>) {
        let (runtime, ctx, items) = history_runtime();
        let mut sessions = vec![runtime];
        let at = anchor_of(&row, &items);

        let forked = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        }
        .apply_own(0, |reply| SessionCommand::Fork {
            at: Some(at),
            into: None,
            reply,
        })
        .unwrap();

        assert_eq!(forked.session.messages(), &items[..2]);
        assert_eq!(
            forked.draft.as_ref().map(|draft| draft.text.as_str()),
            draft
        );
        assert_eq!(sessions[0].app.state.session.messages(), items);
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    /// A controller's fork at an anchor the conversation lacks is refused as an anchor it got
    /// wrong, which its server answers as the client's mistake.
    #[test_case(|_| HistoryAnchor::Reply { message: MessageId::generate() } ; "unknown_message")]
    #[test_case(|items| HistoryAnchor::Thought { message: items[1].group_id, part: 0 } ; "thought_run_the_reply_lacks")]
    #[test_case(|_| HistoryAnchor::ToolCall { call_id: UNKNOWN_CALL_ID.into() } ; "unknown_call")]
    fn history_control_refuses_a_fork_at_an_anchor_the_conversation_lacks(
        anchor: fn(&[HistoryItem]) -> HistoryAnchor,
    ) {
        let (runtime, ctx, items) = history_runtime();
        let mut sessions = vec![runtime];

        let refused = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        }
        .apply_own(0, |reply| SessionCommand::Fork {
            at: Some(anchor(&items)),
            into: None,
            reply,
        });

        assert!(
            matches!(
                refused,
                Err(ControlError::Rewind(RewindError::UnknownAnchor(_)))
            ),
            "{:?}",
            refused.map(|forked| forked.session.id)
        );
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    enum Placement {
        Source,
        Local,
        Remote,
    }

    #[test_case(Placement::Source; "source_directory")]
    #[test_case(Placement::Local; "requested_directory")]
    #[test_case(Placement::Remote; "requested_workspace")]
    fn history_control_fork_into_saves_the_reserved_session_where_placed(placement: Placement) {
        let (runtime, ctx, items) = history_runtime();
        let mut sessions = vec![runtime];
        let elsewhere = TempDir::new().unwrap();
        let place = match placement {
            Placement::Source => None,
            Placement::Local => Some(ForkPlace {
                cwd: elsewhere.path().to_string_lossy().into_owned(),
                workspace_binding: None,
            }),
            Placement::Remote => {
                let workspace = remote_workspace_session();
                Some(ForkPlace {
                    cwd: REMOTE_FORK_CWD.into(),
                    workspace_binding: Some(
                        StoredWorkspaceBinding::new_with_cursor(
                            workspace.binding().clone(),
                            workspace.cursor().clone(),
                            None,
                        )
                        .unwrap(),
                    ),
                })
            }
        };
        let (expected_cwd, expected_binding) = place.as_ref().map_or_else(
            || {
                let source = &sessions[0].app.state.session;
                (source.cwd.clone(), source.workspace_binding().cloned())
            },
            |place| {
                let binding = place
                    .workspace_binding
                    .clone()
                    .unwrap_or_else(|| StoredWorkspaceBinding::local_from_cwd(&place.cwd));
                (place.cwd.clone(), Some(binding))
            },
        );
        let reserved = SessionRef::generate();
        let lease = SessionLease::acquire(&sessions[0].app.storage, reserved.id()).unwrap();
        let forked = SessionControls {
            sessions: &mut sessions,
            ctx: &ctx,
        }
        .apply_own(0, |reply| SessionCommand::Fork {
            at: None,
            into: Some(Box::new(ForkInto {
                session: reserved.clone(),
                lease: Arc::new(lease),
                place,
            })),
            reply,
        })
        .unwrap();
        assert_eq!(forked.session.id, reserved.id());
        let persisted = crate::load_app_session(reserved.id(), &sessions[0].app.storage).unwrap();
        assert_eq!(persisted.cwd, expected_cwd);
        assert_eq!(persisted.workspace_binding().cloned(), expected_binding);
        assert_eq!(persisted.messages(), &items[..2]);
        for runtime in sessions {
            runtime.handles.cancel();
        }
    }

    /// A rebind of `runtime`'s session to `NEXT_DIRECTORY`, as the remote workspace the tab
    /// reopens it on first resolves the move for whoever runs the session.
    fn remote_rebind_target(
        runtime: &mut SessionRuntime,
        ctx: &mut SpawnCtx,
    ) -> WorkspaceRebindTarget {
        let (workspace, _) = remote_workspace(REMOTE_BINDING, "");
        let binding = StoredWorkspaceBinding::new_with_cursor(
            workspace.binding().clone(),
            workspace.cursor().clone(),
            None,
        )
        .unwrap();
        let session = AppSession::new_with_workspace(INPUT_TEXT, ".", binding.clone());
        runtime.lease = Arc::new(SessionLease::acquire(&ctx.storage, session.id).unwrap());
        runtime.app.state.session = Arc::new(session);
        runtime.app.workspace_session = Some(workspace.clone());
        let context = smol::block_on(
            caudra_agent::remote_project_context::load_remote_project_context(
                &workspace,
                FeatureFlags::all(),
            ),
        )
        .unwrap();
        runtime.app.remote_project_context = Some(Arc::clone(&context));
        ctx.remote_platform = Some(REMOTE_PLATFORM.into());
        ctx.host_cwd = Some(env::current_dir().unwrap());
        runtime.open_session(ctx).unwrap();
        let resolved = smol::block_on(
            workspace
                .workspace()
                .services()
                .read
                .as_ref()
                .unwrap()
                .navigate_directory(
                    workspace.binding(),
                    workspace.cursor(),
                    &DirectoryNavigation::new(NEXT_DIRECTORY).unwrap(),
                ),
        )
        .unwrap();
        let next = resolved.cursor.clone();
        let change = RemoteDirectoryChange {
            workspace: workspace.with_cursor(resolved).unwrap(),
            binding: binding.with_cursor(next).unwrap(),
            context,
            display_path: NEXT_DIRECTORY.into(),
        };
        WorkspaceRebindTarget::Remote {
            previous: workspace.cursor().clone(),
            change: Box::new(change),
        }
    }

    #[test_case(false, false; "rebind")]
    #[test_case(true, false; "stale_cursor")]
    #[test_case(false, true; "work_arrived")]
    fn workspace_rebind_remote_preserves_cursor_and_quiescence_fences(stale: bool, busy: bool) {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let mut target = remote_rebind_target(&mut runtime, &mut ctx);
        if stale && let WorkspaceRebindTarget::Remote { previous, change } = &mut target {
            *previous = change.workspace.cursor().clone();
        }
        if busy {
            runtime.app.status = Status::Streaming;
        }
        let before = runtime.app.run_id;
        let result = runtime.own(
            |reply| SessionCommand::Transition {
                transition: Transition::Rebind(Box::new(target)),
                reply,
            },
            &ctx,
        );
        if stale || busy {
            assert!(matches!(
                result,
                Err(ControlError::Failed(reason)) if reason == if stale {
                        WORKSPACE_CURSOR_CHANGED
                    } else {
                        WORKSPACE_ACQUIRED_WORK
                    }
            ));
            assert_eq!(runtime.app.state.session.cwd, ".");
            assert_eq!(runtime.app.run_id, before);
        } else {
            let receipt = result.unwrap();
            assert_eq!(runtime.app.state.session.cwd, NEXT_DIRECTORY);
            assert!(receipt.boundary_run_id >= before);
            assert_eq!(runtime.app.run_id, receipt.boundary_run_id);
            let persisted =
                crate::load_app_session(runtime.app.state.session.id, &runtime.app.storage)
                    .unwrap();
            assert_eq!(
                Some(runtime.app.workspace_session.as_ref().unwrap().cursor()),
                persisted.workspace_binding().unwrap().cursor()
            );
        }
        runtime.handles.cancel();
    }

    /// The tab's runtime, but for the requests `held` picks, which it takes up once the test
    /// opens the gate.
    struct Gated {
        runtime: Arc<dyn SessionControl>,
        gate: flume::Receiver<()>,
        held: fn(&SessionRequest) -> bool,
    }

    fn rebinds(request: &SessionRequest) -> bool {
        matches!(
            request,
            SessionRequest::Command(SessionCommand::Transition {
                transition: Transition::Rebind(_),
                ..
            })
        )
    }

    fn titles(request: &SessionRequest) -> bool {
        matches!(
            request,
            SessionRequest::Command(SessionCommand::SetTitle { .. })
        )
    }

    impl RunControl for Gated {
        fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
            self.runtime.run_command(command)
        }
    }

    impl TaskControl for Gated {
        fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
            self.runtime.task_control(target, operation)
        }
    }

    impl WorkflowControl for Gated {
        fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
            self.runtime.workflow_control(request)
        }
    }

    impl AutomationControl for Gated {
        fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
            self.runtime.automation_control(request)
        }

        fn automation_signal(&self, signal: SessionSignal) {
            self.runtime.automation_signal(signal);
        }
    }

    impl SessionControl for Gated {
        fn capabilities(&self) -> ControlCapabilities {
            self.runtime.capabilities()
        }

        fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
            if !(self.held)(&request) {
                return self.runtime.request(request);
            }
            let runtime = Arc::clone(&self.runtime);
            let gate = self.gate.clone();
            thread::spawn(move || {
                let _ = gate.recv();
                let _ = runtime.request(request);
            });
            Ok(())
        }
    }

    /// The directory a native `/cd` resolved for the first tab, moving it as `target` does.
    fn resolved(target: &WorkspaceRebindTarget) -> Wake {
        let WorkspaceRebindTarget::Remote { previous, change } = target else {
            panic!("{REMOTE_TARGET}");
        };
        Wake::Shell(
            0,
            ShellEvent::RemoteDirectoryResolved {
                previous: previous.clone(),
                result: Box::new(Ok(RemoteDirectoryChange::clone(change))),
            },
        )
    }

    /// Takes up what the loop hears until the first tab's step landed.
    fn land_step(event_loop: &mut EventLoop<'_>) {
        let deadline = Instant::now() + REPLY_DEADLINE;
        while event_loop.sessions[0].stepping() {
            let wake = event_loop
                .next_wake(deadline.saturating_duration_since(Instant::now()))
                .expect(STEP_NEVER_LANDED);
            event_loop.handle_wake(wake).unwrap();
        }
    }

    /// The tab moved to `NEXT_DIRECTORY` and saved itself there.
    fn assert_moved(runtime: &SessionRuntime) {
        assert_eq!(runtime.app.state.session.cwd, NEXT_DIRECTORY);
        assert_eq!(
            runtime.app.status_bar.flash_text(),
            Some(format!("cd {NEXT_DIRECTORY}").as_str())
        );
        let persisted =
            crate::load_app_session(runtime.app.state.session.id, &runtime.app.storage).unwrap();
        assert_eq!(
            Some(runtime.app.workspace_session.as_ref().unwrap().cursor()),
            persisted.workspace_binding().unwrap().cursor()
        );
    }

    #[test]
    fn a_remote_cd_never_waits_on_the_session_runtime() {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let target = remote_rebind_target(&mut runtime, &mut ctx);
        let (release, gate) = flume::bounded::<()>(0);
        runtime.handles.wrap_control(|runtime| {
            Arc::new(Gated {
                runtime,
                gate,
                held: rebinds,
            })
        });
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (started, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(REPLY_DEADLINE).is_err();
            drop(release);
            stalled
        });

        event_loop.handle_wake(resolved(&target)).unwrap();
        let held = event_loop.sessions[0].stepping();
        let _ = started.send(());

        assert!(!watchdog.join().unwrap(), "{CD_STALLED}");
        assert!(held, "{CD_STALLED}");
        land_step(&mut event_loop);
        assert_moved(&event_loop.sessions[0]);
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_remote_cd_never_waits_on_the_session_save() {
        const CD_STALLED: &str = "a remote cd must not wait on the shared writer";
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let target = remote_rebind_target(&mut runtime, &mut ctx);
        let paused = ctx.storage_writer.pause();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (saving, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(REPLY_DEADLINE).is_err();
            drop(paused);
            stalled
        });

        // The runtime stores the moved session before it answers the move, so the tab waits
        // on the paused writer in its first stage.
        event_loop.handle_wake(resolved(&target)).unwrap();
        let held = event_loop.sessions[0].stepping();
        let _ = saving.send(());

        assert!(!watchdog.join().unwrap(), "{CD_STALLED}");
        assert!(held, "{CD_STALLED}");
        land_step(&mut event_loop);
        assert_moved(&event_loop.sessions[0]);
        event_loop.sessions.remove(0).handles.cancel();
    }

    const TITLE_STALLED: &str = "naming a tab must not wait on the loop for its session's reply";
    const KEY_UNTAKEN_WHILE_NAMING: &str =
        "a key pressed while the tab's session names it is taken";
    const TITLE_UNLANDED: &str = "the tab never took up the title its session saved";

    /// The session of a tab answers the title the tab asked for late: meanwhile the tab paints
    /// and takes keys, and it takes the title up once the session answered.
    #[test]
    fn a_title_its_session_answers_late_never_waits_on_the_loop() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let id = runtime.id();
        let (release, gate) = flume::bounded::<()>(0);
        runtime.handles.wrap_control(|runtime| {
            Arc::new(Gated {
                runtime,
                gate,
                held: titles,
            })
        });
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (named, watchdog) = release_after(release);

        event_loop
            .handle_wake(Wake::Title(GeneratedTitle {
                id,
                result: Ok(LOCAL_TITLE.into()),
            }))
            .unwrap();
        event_loop.paint().unwrap();
        event_loop.input.feed(Event::FocusGained);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let taken = event_loop.input.receiver().is_empty();
        let _ = named.send(());

        assert!(!watchdog.join().unwrap(), "{TITLE_STALLED}");
        assert!(taken, "{KEY_UNTAKEN_WHILE_NAMING}");
        drive_while(&mut event_loop, |event_loop| {
            event_loop.sessions[0].app.state.session.title != LOCAL_TITLE
        });
        assert_eq!(
            event_loop.sessions[0].app.state.session.title, LOCAL_TITLE,
            "{TITLE_UNLANDED}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    const TITLE_WAITED_OUT_REWIND: &str =
        "a title landing during a rewind must not wait on the loop for the rewind";
    const PARK_NEVER_ENTERED: &str = "the workflow runtime never took the parking request";
    const REWIND_UNSTARTED: &str = "the tab never started its rewind";

    /// A generated title lands while the tab's runtime rewinds it and waits on a busy workflow
    /// runtime for its workspace's tabs: the loop names the tab and paints without waiting the
    /// rewind out, and the rewind lands once the workflow runtime is free.
    #[test]
    fn a_title_landing_during_a_rewind_never_waits_the_rewind_out() {
        let (runtime, ctx, _turns, _changes) = runtime_scripted_tab(|_, _, ctx| {
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
        });
        let id = runtime.id();
        let workflow = runtime_workflow(&runtime.handles).expect(PARK_NEVER_ENTERED);
        let (entered, parked) = flume::bounded(1);
        let (lift, release) = flume::bounded::<()>(1);
        smol::spawn(async move { workflow.park(entered, release).await }).detach();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let park_entered = parked.recv_timeout(REPLY_DEADLINE);
        let (named, watchdog) = release_after(lift);

        event_loop.start_restore(0, Restore::Rewind { message: None });
        let rewinding = event_loop.sessions[0].stepping();
        event_loop
            .handle_wake(Wake::Title(GeneratedTitle {
                id,
                result: Ok(LOCAL_TITLE.into()),
            }))
            .unwrap();
        event_loop.paint().unwrap();
        let _ = named.send(());

        assert!(!watchdog.join().unwrap(), "{TITLE_WAITED_OUT_REWIND}");
        assert_eq!(park_entered, Ok(()), "{PARK_NEVER_ENTERED}");
        assert!(rewinding, "{REWIND_UNSTARTED}");
        land_step(&mut event_loop);
        drive_while(&mut event_loop, |event_loop| {
            event_loop.sessions[0].app.state.session.title != LOCAL_TITLE
        });
        assert_eq!(
            event_loop.sessions[0].app.state.session.title, LOCAL_TITLE,
            "{TITLE_UNLANDED}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    const GOAL_CLEAR_COMMAND: &str = "/goal clear";
    const ANSWER_STALLED: &str = "the tab must not wait on the loop for its session's answer";
    const KEY_UNTAKEN_WHILE_ANSWERING: &str =
        "a key pressed while the tab waits on its session's answer is taken";
    const ANSWER_UNLANDED: &str = "the tab never showed the answer its session gave late";

    fn goal_clears(request: &SessionRequest) -> bool {
        matches!(
            request,
            SessionRequest::Command(SessionCommand::Goal(GoalRequest::Clear { .. }))
        )
    }

    /// The session of a tab answers what the tab asked of it late: meanwhile the loop paints
    /// and takes keys, and the tab shows the answer once it came.
    #[test]
    fn an_answer_its_session_gives_late_never_waits_on_the_loop() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (release, gate) = flume::bounded::<()>(0);
        let held = runtime.app.session_runtime.take().map(|runtime| {
            Arc::new(Gated {
                runtime,
                gate,
                held: goal_clears,
            }) as Arc<dyn SessionControl>
        });
        runtime.app.session_runtime = held;
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (answered, watchdog) = release_after(release);

        let actions = event_loop.sessions[0]
            .app
            .run_cmdline(GOAL_CLEAR_COMMAND, 0)
            .unwrap();
        event_loop.dispatch(0, actions);
        event_loop
            .ctx
            .replies
            .await_answers(&mut event_loop.sessions[0]);
        event_loop.paint().unwrap();
        event_loop.input.feed(Event::FocusGained);
        while let Some(wake) = event_loop.next_wake(Duration::ZERO) {
            event_loop.handle_wake(wake).unwrap();
        }
        let taken = event_loop.input.receiver().is_empty();
        let _ = answered.send(());

        assert!(!watchdog.join().unwrap(), "{ANSWER_STALLED}");
        assert!(taken, "{KEY_UNTAKEN_WHILE_ANSWERING}");
        drive_while(&mut event_loop, |event_loop| {
            event_loop.sessions[0].app.status_bar.flash_text() != Some(NO_GOAL)
        });
        assert_eq!(
            event_loop.sessions[0].app.status_bar.flash_text(),
            Some(NO_GOAL),
            "{ANSWER_UNLANDED}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    const NO_SESSION_RUNTIME: &str = "the tab runs no session runtime";

    /// The tab waits on an answer only from the runtime it runs: one a runtime it ran before
    /// owes lands nowhere.
    #[test_case(false, 1; "same_runtime")]
    #[test_case(true, 0; "runtime_replaced")]
    fn an_answer_lands_only_from_the_runtime_the_tab_runs(replaced: bool, awaited: usize) {
        let (mut runtime, _ctx) = idle_runtime_with_context();
        let (release, gate) = flume::bounded::<()>(0);
        let session_runtime = runtime
            .app
            .session_runtime
            .take()
            .expect(NO_SESSION_RUNTIME);
        runtime.app.session_runtime = Some(Arc::new(Gated {
            runtime: Arc::clone(&session_runtime),
            gate,
            held: goal_clears,
        }));

        runtime.app.run_cmdline(GOAL_CLEAR_COMMAND, 0).unwrap();
        if replaced {
            runtime.app.session_runtime = Some(session_runtime);
        }

        assert_eq!(runtime.app.take_pending_answers().len(), awaited);
        drop(release);
        runtime.handles.cancel();
    }

    #[test]
    fn a_remote_cd_is_stored_by_the_runtime_writing_the_session() {
        let (mut runtime, mut ctx) = idle_runtime_tripwired();
        let target = remote_rebind_target(&mut runtime, &mut ctx);
        // The tab's own writer shares the runtime's lineage, so a write of its own would land
        // unnoticed: held, it shows the tab never waits on it.
        let _held = ctx.storage_writer.pause();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        event_loop.handle_wake(resolved(&target)).unwrap();
        land_step(&mut event_loop);

        assert_moved(&event_loop.sessions[0]);
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// The runtime writing the session publishes its permissions as it stores the first run,
    /// so the tab's thread neither saves nor waits on a save, even one its writer holds.
    #[test]
    fn a_first_run_leaves_publishing_permissions_to_the_runtime_writing_it() {
        let (mut runtime, ctx) = idle_runtime_tripwired();
        let stored = ctx.storage_writer.generation();
        let (released, watchdog) = release_after(ctx.storage_writer.pause());

        let published = runtime.app.publish_conversation_permissions();
        let _ = released.send(());

        assert!(!watchdog.join().unwrap(), "{PUBLISH_WAITED}");
        assert_eq!(published, Ok(()));
        assert!(
            !runtime.app.conversation_permissions.is_published(),
            "{PUBLISH_WAITED}"
        );
        assert_eq!(
            ctx.storage_writer.generation(),
            stored,
            "{TAB_STORED_GRANT_ROW}"
        );
        runtime.handles.cancel();
    }

    #[test]
    fn a_runtime_tab_without_client_state_admits_its_first_run() {
        let (mut runtime, _ctx) = idle_runtime_with_context();
        runtime.app.client_state_sink = None;

        let admitted = runtime.app.admit_run();

        assert_eq!(admitted, Ok(()));
        runtime.handles.cancel();
    }

    #[test]
    fn a_tab_moving_on_leaves_the_session_it_retires_to_the_runtime_writing_it() {
        let (mut runtime, ctx, _, _) = tripwired_tab();
        let stored = ctx.storage_writer.generation();

        let reset = runtime.app.try_reset_session();

        assert_eq!(reset.err(), None);
        assert_eq!(
            ctx.storage_writer.generation(),
            stored,
            "{TAB_SAVED_AT_RETIRE}"
        );
        runtime.handles.cancel();
    }

    #[test]
    fn a_relocating_exit_leaves_a_session_to_the_runtime_writing_it() {
        let (runtime, ctx, _, _) = scripted_tab();
        let cwd = PathBuf::from(&runtime.app.state.session.cwd);
        let reload = tab_roots_only(&cwd);
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        event_loop.relocation = Some(PendingRelocation {
            handoff: Handoff::Worktree(WorktreeRequest::Remove(RemoveRequest {
                root: cwd.clone(),
                main_root: cwd,
                branch: None,
                changes: Changes::None,
            })),
            _workflows: Vec::new(),
        });

        let exited = event_loop.shutdown(PaneState::Idle);

        // The tab's save would race the row its runtime stored, so it fails the relocation.
        assert!(exited.is_ok(), "{TAB_SAVED_AT_EXIT}: {:?}", exited.err());
    }

    #[test]
    fn a_local_cd_saves_a_tab_through_the_runtime_writing_it() {
        let (runtime, ctx, _, _) = tripwired_tab();
        let (stored, watchdog) = release_after(ctx.storage_writer.pause());
        let destination = tempfile::tempdir().unwrap();
        let cwd = canonical_cwd(destination.path()).unwrap();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let id = event_loop.sessions[0].id();
        let moved = event_loop.change_working_directory_now(0, cwd.clone());
        land_tab_saves(&mut event_loop);
        let recorded = SessionDatabase::open_state(&event_loop.ctx.storage)
            .unwrap()
            .local_session_cwd(id)
            .unwrap();
        let _ = stored.send(());

        assert!(moved);
        assert!(!watchdog.join().unwrap(), "{TAB_SAVED_ITSELF}");
        let flashed = format!("cd {}", cwd.display());
        assert_eq!(
            event_loop.sessions[0].app.status_bar.flash_text(),
            Some(flashed.as_str())
        );
        assert_eq!(
            recorded.as_deref(),
            Some(cwd.to_string_lossy().as_ref()),
            "{CD_NOT_STORED}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// The runtime writing the session stores a pick as the tab commits it, so the session
    /// reopens on the model, thinking and speed the tab picked though no run took them.
    #[test]
    fn a_runtime_tab_reopens_on_a_pick_no_run_took() {
        let (mut runtime, ctx, _, _) = scripted_tab();
        let id = runtime.id();
        let storage = ctx.storage.clone();
        runtime
            .change_model_with(REASONING_MODEL, App::select_model, &ctx)
            .unwrap();
        runtime.app.set_thinking(SELECTED_THINKING).unwrap();
        runtime.app.set_fast(true).unwrap();
        runtime.commit_selection();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let exited = event_loop.shutdown(PaneState::Idle);
        let stored = crate::load_app_session(id, &storage).unwrap();

        assert!(exited.is_ok(), "{:?}", exited.err());
        assert_eq!(
            (
                stored.model.as_str(),
                stored.meta.thinking,
                stored.meta.fast
            ),
            (
                REASONING_MODEL,
                Some(StoredThinking::Effort {
                    level: SELECTED_THINKING.into()
                }),
                true
            ),
            "{PICK_NOT_STORED}"
        );
    }

    #[test]
    fn a_relocation_saves_a_tab_through_the_runtime_writing_it() {
        let (mut runtime, ctx, _, _) = tripwired_tab();
        runtime.app.input_box.set_input(GUARDED_DRAFT.into());
        let id = runtime.id();
        let (stored, watchdog) = release_after(ctx.storage_writer.pause());
        let mut terminal = undrawn_terminal();
        let destination = tempfile::tempdir().unwrap();
        let mut event_loop = relocating_loop(&mut terminal, runtime, ctx, destination.path());

        land_tab_saves(&mut event_loop);
        let recorded = crate::load_app_session(id, &event_loop.ctx.storage).unwrap();
        let _ = stored.send(());

        assert!(!watchdog.join().unwrap(), "{TAB_SAVED_ITSELF}");
        assert!(
            event_loop.relocation.is_some(),
            "{:?}",
            event_loop.sessions[0].app.status_bar.flash_text()
        );
        assert_eq!(
            recorded.meta.input_draft.as_deref(),
            Some(GUARDED_DRAFT),
            "{DRAFT_NOT_STORED}"
        );
        event_loop.relocation = None;
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_sandbox_transition_saves_a_tab_through_the_runtime_writing_it() {
        let (runtime, ctx, _, _) = tripwired_tab();
        let (stored, watchdog) = release_after(ctx.storage_writer.pause());
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let refused = sandbox_refusal(&mut event_loop);
        let _ = stored.send(());

        assert!(!watchdog.join().unwrap(), "{TAB_SAVED_ITSELF}");
        assert_eq!(refused, None);
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// Why the loop refused a sandbox transition, once the saves it waits on landed.
    fn sandbox_refusal(event_loop: &mut EventLoop<'_>) -> Option<String> {
        let deadline = Instant::now() + REPLY_DEADLINE;
        loop {
            match event_loop.sandbox_gate(true) {
                Ok(None) => assert!(Instant::now() < deadline, "{TAB_SAVES_NEVER_LANDED}"),
                gated => return gated.err(),
            }
            if let Some(wake) = event_loop.next_wake(SAVE_POLL) {
                event_loop.handle_wake(wake).unwrap();
            }
        }
    }

    /// What a tab asks that waits on the tab's save first.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy)]
    enum SavedFirst {
        Relocation,
        Sandbox,
        LocalCd,
        Exit,
    }

    /// R-6SAVE: only the tab that opened a session saves its client state, so a joined tab
    /// answers its own save at once, and a relocation, a sandbox change, a local cd and an
    /// exit each go through on it as on a tab that holds the session's slot.
    #[cfg(unix)]
    #[test_case(SavedFirst::Relocation, false ; "relocation_in_place")]
    #[test_case(SavedFirst::Relocation, true ; "relocation_joined")]
    #[test_case(SavedFirst::Sandbox, false ; "sandbox_in_place")]
    #[test_case(SavedFirst::Sandbox, true ; "sandbox_joined")]
    #[test_case(SavedFirst::LocalCd, false ; "local_cd_in_place")]
    #[test_case(SavedFirst::LocalCd, true ; "local_cd_joined")]
    #[test_case(SavedFirst::Exit, false ; "exit_in_place")]
    #[test_case(SavedFirst::Exit, true ; "exit_joined")]
    fn what_waits_on_the_tabs_save_goes_through_wherever_it_runs(asked: SavedFirst, joined: bool) {
        let (runtime, ctx) = stored_runtime_prepared(|app, ctx| {
            ctx.opener = opener_hosted(ctx.storage.clone(), test_model(), joined);
            crate::push_history_message(app.state.session_mut(), Message::user(INPUT_TEXT.into()));
        });
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let destination = tempfile::tempdir().unwrap();
        let mut terminal = undrawn_terminal();
        let mut event_loop = match asked {
            SavedFirst::Relocation => {
                relocating_loop(&mut terminal, runtime, ctx, destination.path())
            }
            _ => quiet_event_loop(&mut terminal, vec![runtime], ctx, reload),
        };

        match asked {
            SavedFirst::Relocation => {
                land_tab_saves(&mut event_loop);
                let flashed = event_loop.sessions[0].app.status_bar.flash_text();
                assert!(event_loop.relocation.is_some(), "{flashed:?}");
                event_loop.relocation = None;
            }
            SavedFirst::Sandbox => assert_eq!(sandbox_refusal(&mut event_loop), None),
            SavedFirst::LocalCd => {
                let cwd = canonical_cwd(destination.path()).unwrap();
                assert!(event_loop.change_working_directory_now(0, cwd.clone()));
                land_tab_saves(&mut event_loop);
                let flashed = format!("cd {}", cwd.display());
                assert_eq!(
                    event_loop.sessions[0].app.status_bar.flash_text(),
                    Some(flashed.as_str())
                );
            }
            SavedFirst::Exit => {
                let exited = event_loop.shutdown(PaneState::Idle);
                assert!(exited.is_ok(), "{:?}", exited.err());
                return;
            }
        }
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_tab_holds_its_next_turn_while_a_workspace_change_waits_on_its_save() {
        let (runtime, ctx) = idle_runtime_with_context();
        let (stored, watchdog) = release_after(ctx.storage_writer.pause());
        let mut terminal = undrawn_terminal();
        let destination = tempfile::tempdir().unwrap();
        let mut event_loop = relocating_loop(&mut terminal, runtime, ctx, destination.path());

        let _ = event_loop.tick();
        let _ = event_loop.drain_channels().unwrap();
        let held = event_loop.sessions[0].handles.queue.turn_held();
        let _ = stored.send(());
        land_tab_saves(&mut event_loop);

        assert!(!watchdog.join().unwrap());
        assert!(held, "{TURN_TAKEN_WHILE_STORING}");
        assert!(event_loop.relocation.is_some());
        event_loop.relocation = None;
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// Leaves the writer with a save that keeps failing, of a session no tab holds: its row was
    /// deleted under the writer, which holds no recreation for it.
    fn keep_a_save_failing(ctx: &SpawnCtx, cwd: &str) {
        let mut session = AppSession::new(REASONING_MODEL, cwd);
        crate::push_history_message(&mut session, Message::user(INPUT_TEXT.into()));
        ctx.storage_writer
            .save_sync(Arc::new(session.clone()))
            .unwrap();
        AppSession::delete_for_recreation(session.id, &ctx.storage, None).unwrap();
        crate::push_history_message(&mut session, Message::user(SHELL_RESULT.into()));
        assert!(
            ctx.storage_writer.save_sync(Arc::new(session)).is_err(),
            "{SAVE_DID_NOT_FAIL}"
        );
    }

    /// A relocating exit stops the writer once every tab stopped, and a save still failing
    /// fails that stop, which ended the TUI. The change is refused while the tabs still run.
    #[test_case(true ; "relocation")]
    #[test_case(false ; "worktree")]
    fn a_workspace_change_is_refused_while_a_save_keeps_failing(relocation: bool) {
        let (runtime, ctx) = idle_runtime_with_context();
        let cwd = runtime.app.state.session.cwd.clone();
        keep_a_save_failing(&ctx, &cwd);
        let mut terminal = undrawn_terminal();
        let destination = tempfile::tempdir().unwrap();
        let mut event_loop = if relocation {
            relocating_loop(&mut terminal, runtime, ctx, destination.path())
        } else {
            let reload = tab_roots_only(Path::new(&cwd));
            let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
            let requester = event_loop.sessions[0].id();
            event_loop.settle_local_removal(RemovalProgress::Vacated {
                request: WorktreeRequest::Remove(RemoveRequest {
                    root: PathBuf::from(&cwd),
                    main_root: PathBuf::from(&cwd),
                    branch: None,
                    changes: Changes::None,
                }),
                requester,
            });
            event_loop
        };

        land_tab_saves(&mut event_loop);

        assert!(event_loop.relocation.is_none(), "{FAILING_SAVE_RELOCATED}");
        assert!(
            event_loop.sessions[0]
                .app
                .status_bar
                .flash_text()
                .is_some_and(|flash| flash.starts_with(WORKSPACE_UNSETTLED)),
            "{:?}",
            event_loop.sessions[0].app.status_bar.flash_text()
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// A draft wrote the tab's row, and the tab emptied it a moment before the exit, sooner
    /// than any checkpoint offered the runtime the empty draft. The exit leaves no row behind.
    #[test]
    fn a_tab_emptied_just_before_exit_leaves_no_row() {
        const EMPTIED_ROW_LEFT: &str = "a tab emptied just before exit left its row behind";
        let (mut runtime, ctx) = idle_runtime_with_context();
        let id = runtime.id();
        let storage = ctx.storage.clone();
        runtime.app.input_box.set_input(GUARDED_DRAFT.into());
        runtime.app.checkpoint_now();
        runtime.app.offer_answered().recv().unwrap().unwrap();
        assert!(
            crate::load_app_session(id, &storage).is_ok(),
            "{DRAFT_NOT_STORED}"
        );
        runtime.app.input_box.set_input(String::new());
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let exited = event_loop.shutdown(PaneState::Idle);

        assert!(exited.is_ok(), "{:?}", exited.err());
        assert!(
            crate::load_app_session(id, &storage).is_err(),
            "{EMPTIED_ROW_LEFT}"
        );
    }

    #[test]
    fn saves_no_workspace_change_waits_on_any_more_let_the_tabs_turns_go() {
        let (runtime, ctx) = idle_runtime_with_context();
        let (stored, watchdog) = release_after(ctx.storage_writer.pause());
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let gated = event_loop.sandbox_gate(true);
        let waited = matches!(gated, Ok(None));
        for _ in 0..2 {
            let _ = event_loop.tick();
        }
        let _ = stored.send(());

        assert!(!watchdog.join().unwrap());
        assert!(waited);
        assert!(event_loop.tab_saves.is_none(), "{UNASKED_SAVES_KEPT}");
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// A loop over `runtime` whose tab just asked to move its session to `destination`.
    fn relocating_loop<'a>(
        terminal: &'a mut DefaultTerminal,
        runtime: SessionRuntime,
        ctx: SpawnCtx,
        destination: &Path,
    ) -> EventLoop<'a> {
        let cwd = runtime.app.state.session.cwd.clone();
        let reload = tab_roots_only(Path::new(&cwd));
        let mut event_loop = quiet_event_loop(terminal, vec![runtime], ctx, reload);
        let request = SessionRelocation {
            sessions: event_loop.relocation_inventory().unwrap(),
            source_cwd: Some(cwd),
            destination: canonical_cwd(destination)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            include_project_usage: false,
            keep_plan: false,
        };
        event_loop.handle_action(
            0,
            Action::RelocateSessions {
                request,
                donor: None,
            },
        );
        event_loop
    }

    /// Runs the loop until the saves its workspace changes wait on have landed.
    fn land_tab_saves(event_loop: &mut EventLoop<'_>) {
        let deadline = Instant::now() + REPLY_DEADLINE;
        while event_loop.relocating.is_some()
            || event_loop.relocation_reserving.is_some()
            || event_loop.tab_saves.is_some()
            || event_loop.cd_saves.is_some()
        {
            assert!(Instant::now() < deadline, "{TAB_SAVES_NEVER_LANDED}");
            if let Some(wake) = event_loop.next_wake(SAVE_POLL) {
                event_loop.handle_wake(wake).unwrap();
            }
            let _ = event_loop.tick();
        }
    }

    #[test]
    fn a_remote_cd_resolved_behind_another_sees_the_cursor_it_moved() {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let target = remote_rebind_target(&mut runtime, &mut ctx);
        let shell_tx = runtime.shell_tx.clone();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let Wake::Shell(_, behind) = resolved(&target) else {
            panic!("{REMOTE_TARGET}");
        };
        shell_tx.send(behind).unwrap();

        event_loop.handle_wake(resolved(&target)).unwrap();
        land_step(&mut event_loop);
        assert_moved(&event_loop.sessions[0]);
        while !event_loop.sessions[0].shell_rx.is_empty() {
            let wake = event_loop
                .next_wake(REPLY_DEADLINE)
                .expect(STEP_NEVER_LANDED);
            event_loop.handle_wake(wake).unwrap();
        }

        assert!(!event_loop.sessions[0].stepping());
        assert_eq!(
            event_loop.sessions[0].app.status_bar.flash_text(),
            Some(WORKSPACE_CURSOR_CHANGED)
        );
        assert_eq!(event_loop.sessions[0].app.state.session.cwd, NEXT_DIRECTORY);
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// A tab over [`two_turns`] whose runtime restores the session through the scripted store.
    fn scripted_tab() -> (SessionRuntime, SpawnCtx, Turns, Arc<ScriptedChanges>) {
        runtime_scripted_tab(|_, _, _| {})
    }

    /// [`scripted_tab`] with [`tripwire_writer`] in the tab.
    fn tripwired_tab() -> (SessionRuntime, SpawnCtx, Turns, Arc<ScriptedChanges>) {
        runtime_scripted_tab(|_, _, ctx| tripwire_writer(ctx))
    }

    /// The tab [`scripted_tab`] opens, over a store
    /// `leave` leaves as it was found, before the tab opens with `ctx`.
    fn runtime_scripted_tab(
        leave: impl FnOnce(&ScriptedChanges, &Turns, &mut SpawnCtx),
    ) -> (SessionRuntime, SpawnCtx, Turns, Arc<ScriptedChanges>) {
        let turns = two_turns();
        let mut scripted = None;
        let (runtime, ctx) = stored_runtime_prepared(|app, ctx| {
            let changes = script(app, &turns);
            leave(&changes, &turns, ctx);
            let session = app.state.session_mut();
            session.meta.record_coverage = Some(RecordCoverage {
                store: workspace_key(Path::new(&session.cwd)).unwrap(),
                since: None,
            });
            let service: Arc<dyn WorkspaceChangeService> = changes.clone();
            ctx.change_stores =
                ChangeStores::new(Some(Arc::new(move |_: &Path| Some(Arc::clone(&service)))));
            scripted = Some(changes);
        });
        (runtime, ctx, turns, scripted.unwrap())
    }

    /// Starts `restore` on the first tab and lands it, answering whether the session was held
    /// from its next turn while its runtime restored it, with no hold the tab took itself.
    fn restore_first(event_loop: &mut EventLoop<'_>, restore: Restore) -> bool {
        event_loop.start_restore(0, restore);
        let runtime = &event_loop.sessions[0];
        let held = matches!(runtime.app.step, Some(Step::RuntimeRestore { .. }))
            && runtime.handles.queue.turn_held()
            && runtime.restore_transitions.is_empty();
        land_step(event_loop);
        held
    }

    /// Lets `release` go once the test signals or the deadline passes, and answers whether it
    /// passed.
    fn release_after(
        release: impl Send + 'static,
    ) -> (flume::Sender<()>, thread::JoinHandle<bool>) {
        let (returned, done) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = done.recv_timeout(REPLY_DEADLINE).is_err();
            drop(release);
            stalled
        });
        (returned, watchdog)
    }

    #[derive(Debug, Clone, Copy)]
    enum Asked {
        Revert,
        Unrevert,
        Rewind,
    }

    impl Asked {
        /// Leaves the tab where the change service is asked something for this restore: a
        /// revert previewed for a rewind to let go, and one applied for an unrevert to undo.
        fn prepare(self, event_loop: &mut EventLoop<'_>, turns: &Turns) {
            let reverts = match self {
                Self::Revert => 0,
                Self::Rewind => 1,
                Self::Unrevert => 2,
            };
            for _ in 0..reverts {
                let at = turns.second_prompt.into();
                let mode = RestoreMode::Files;
                restore_first(event_loop, Restore::Revert { at, mode });
            }
        }

        fn request(self, turns: &Turns, reply: ControlReply<Restored>) -> SessionCommand {
            match self {
                Self::Revert => SessionCommand::Revert {
                    at: turns.second_prompt.into(),
                    mode: RestoreMode::Files,
                    reply,
                },
                Self::Unrevert => SessionCommand::Unrevert { reply },
                Self::Rewind => SessionCommand::Rewind {
                    message: None,
                    reply,
                },
            }
        }

        fn answered(self, outcome: &RestoreOutcome) -> bool {
            match self {
                Self::Revert => *outcome == RestoreOutcome::Preview,
                Self::Unrevert => *outcome == RestoreOutcome::Applied,
                Self::Rewind => matches!(outcome, RestoreOutcome::Rewound(_)),
            }
        }
    }

    #[test_case(Asked::Revert ; "revert")]
    #[test_case(Asked::Unrevert ; "unrevert")]
    #[test_case(Asked::Rewind ; "rewind")]
    fn a_controller_revert_never_waits_on_the_change_service(asked: Asked) {
        let (runtime, ctx, turns, changes) = scripted_tab();
        let (reply, answer) = ControlReply::channel();
        let request = asked.request(&turns, reply);
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        asked.prepare(&mut event_loop, &turns);
        let (returned, watchdog) = release_after(changes.hold.hold());

        event_loop.start_own(0, request);
        let held = event_loop.sessions[0].restore_pending();
        let early = answer.try_recv();
        let _ = returned.send(());

        assert!(!watchdog.join().unwrap(), "{RESTORE_STALLED}");
        assert!(held, "{RESTORE_STALLED}");
        assert!(early.is_err(), "{RESTORE_UNANSWERED}");
        land_step(&mut event_loop);
        assert!(asked.answered(&answer.try_recv().unwrap().unwrap().outcome));
        assert!(!event_loop.sessions[0].restore_pending());
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_tui_revert_never_waits_on_the_change_service() {
        let (runtime, ctx, turns, changes) = scripted_tab();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (returned, watchdog) = release_after(changes.hold.hold());

        event_loop.dispatch(
            0,
            vec![Action::RevertSession {
                source: DisplaySource::User(turns.second_prompt),
                mode: RestoreMode::Files,
            }],
        );
        let held = event_loop.sessions[0].restore_pending();
        let _ = returned.send(());

        assert!(!watchdog.join().unwrap(), "{RESTORE_STALLED}");
        assert!(held, "{RESTORE_STALLED}");
        land_step(&mut event_loop);
        let flashed = event_loop.sessions[0].app.status_bar.flash_text();
        assert!(flashed.unwrap_or_default().ends_with(REPEAT_TO_CONFIRM));
        assert!(!event_loop.sessions[0].restore_pending());
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_tab_whose_runtime_writes_it_rewinds_and_unreverts_through_that_runtime() {
        let (runtime, ctx, _, _) = scripted_tab();
        let id = runtime.id();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let whole = active_items(&event_loop.sessions[0]);

        let rewind_held = restore_first(&mut event_loop, Restore::Rewind { message: None });
        let rewound = AppSession::load(id, &event_loop.ctx.storage).unwrap();
        let tab = &event_loop.sessions[0];
        let drafted = tab.app.input_box.expanded_text();
        let rewound_head = tab.app.state.session.meta.history_head;
        let followed = (tab.app.run_id, tab.handles.cancels.boundary());
        let kept = active_items(tab);
        let unrevert_held = restore_first(&mut event_loop, Restore::Unrevert);
        let unreverted = AppSession::load(id, &event_loop.ctx.storage).unwrap();
        let tab = &event_loop.sessions[0];

        assert!(rewind_held && unrevert_held, "{RESTORE_HELD_AMISS}");
        assert_eq!(drafted, PROMPT);
        assert_eq!(followed.0, followed.1);
        assert!(kept.0 < whole.0);
        assert_eq!(kept.0, kept.1);
        assert_eq!(rewound.meta.history_head, rewound_head);
        assert!(rewound.meta.pending_revert.is_some());
        assert_eq!(active_items(tab), whole);
        assert_eq!(
            unreverted.meta.history_head,
            tab.app.state.session.meta.history_head
        );
        assert!(unreverted.meta.pending_revert.is_none());
        assert!(tab.app.state.session.meta.pending_revert.is_none());
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test_case(false ; "rewind")]
    #[test_case(true ; "conversation_revert")]
    fn a_tab_restore_moves_the_revert_cell_its_host_watched(reverts: bool) {
        let (runtime, ctx, turns, _) = scripted_tab();
        let watched = Arc::clone(runtime.handles.revert_pending());
        let moves = watched.watch();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let restore = if reverts {
            Restore::Revert {
                at: turns.second_prompt.into(),
                mode: RestoreMode::Conversation,
            }
        } else {
            Restore::Rewind { message: None }
        };

        restore_first(&mut event_loop, restore);
        let rewound = (watched.get(), moves.try_recv().is_ok());
        restore_first(&mut event_loop, Restore::Unrevert);
        let unreverted = (watched.get(), moves.try_recv().is_ok());
        let kept = Arc::ptr_eq(&watched, event_loop.sessions[0].handles.revert_pending());

        assert_eq!(rewound, (true, true), "{PENDING_UNHEARD}");
        assert_eq!(unreverted, (false, true), "{PENDING_UNHEARD}");
        assert!(kept, "{PENDING_UNHEARD}");
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// The record's write version and the saves of the runtime's writer, which the record has
    /// moved with only while no other writer touched it.
    fn record_writes(storage: &StateDir, id: SessionId, runtime: &SessionWriter) -> (i64, u64) {
        runtime.flushed().recv().unwrap().unwrap();
        let version = SessionDatabase::open_read_only(storage)
            .unwrap()
            .write_version(id)
            .unwrap()
            .unwrap();
        (version, runtime.generation())
    }

    /// A tab whose runtime writes its session has no writer of its own for the record: its
    /// checkpoints, the restores it lets go, and the save every Release, Vacate, move out and
    /// remote cd waits on reach the record through the runtime.
    #[test]
    fn a_tab_whose_runtime_writes_its_session_has_no_way_to_write_it() {
        let (runtime, ctx) = stored_runtime_prepared(|_, ctx| tripwire_writer(ctx));
        assert!(
            runtime.app.record_writer.is_none(),
            "{TAB_HOLDS_A_RECORD_WRITER}"
        );
        let id = runtime.id();
        let storage = ctx.storage.clone();
        let runtime_writer = SessionWriter::shared(&storage);
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let tab_writes = event_loop.ctx.storage_writer.generation();
        let (notices, noticed) = flume::unbounded();
        event_loop.ctx.storage_writer.listen(notices);
        let (resumed, watchdog) = release_after(event_loop.ctx.storage_writer.pause());
        let before = record_writes(&storage, id, &runtime_writer);

        event_loop.sessions[0]
            .app
            .input_box
            .set_input(GUARDED_DRAFT.into());
        let handles = &event_loop.sessions[0].handles;
        let reserved = smol::block_on(SessionTransition::reserve_held(
            handles.transition_source(true),
        ))
        .unwrap();
        event_loop.sessions[0].restore_transitions.push(reserved);
        let deadline = Instant::now() + REPLY_DEADLINE;
        while !event_loop.sessions[0].restore_transitions.is_empty() {
            assert!(Instant::now() < deadline, "{TAB_SAVES_NEVER_LANDED}");
            event_loop.checkpoint_all();
            thread::sleep(SAVE_POLL);
        }
        let answered = event_loop.sessions[0]
            .app
            .save_answered()
            .recv_timeout(REPLY_DEADLINE);
        let _ = resumed.send(());

        assert!(matches!(answered, Ok(Ok(()))), "{answered:?}");
        assert!(!watchdog.join().unwrap(), "{TAB_WROTE_ITS_RECORD}");
        event_loop
            .ctx
            .storage_writer
            .flushed()
            .recv()
            .unwrap()
            .unwrap();
        assert_eq!(
            noticed.try_recv(),
            Err(TryRecvError::Empty),
            "{TAB_WROTE_ITS_RECORD}"
        );
        assert_eq!(
            event_loop.ctx.storage_writer.generation(),
            tab_writes,
            "{TAB_WROTE_ITS_RECORD}"
        );
        let after = record_writes(&storage, id, &runtime_writer);
        assert!(after.0 > before.0, "{TAB_SAVES_NEVER_LANDED}");
        assert_eq!(
            after.0 - before.0,
            i64::try_from(after.1 - before.1).unwrap(),
            "{TAB_WROTE_ITS_RECORD}"
        );
        let stored = crate::load_app_session(id, &storage).unwrap();
        assert_eq!(stored.meta.input_draft.as_deref(), Some(GUARDED_DRAFT));
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_tab_whose_runtime_writes_it_never_stores_a_restore_itself() {
        let (runtime, ctx, turns, _) = tripwired_tab();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let stored = event_loop.ctx.storage_writer.generation();
        let (restored, watchdog) = release_after(event_loop.ctx.storage_writer.pause());
        let mut boundaries = vec![event_loop.sessions[0].handles.cancels.boundary()];

        for restore in [
            Restore::Revert {
                at: turns.second_prompt.into(),
                mode: RestoreMode::Files,
            },
            Restore::Revert {
                at: turns.second_prompt.into(),
                mode: RestoreMode::Files,
            },
            Restore::Unrevert,
            Restore::Rewind { message: None },
            Restore::Unrevert,
        ] {
            restore_first(&mut event_loop, restore);
            boundaries.push(event_loop.sessions[0].handles.cancels.boundary());
        }
        let _ = restored.send(());

        assert!(!watchdog.join().unwrap(), "{TAB_STORED_RESTORE}");
        event_loop
            .ctx
            .storage_writer
            .flushed()
            .recv()
            .unwrap()
            .unwrap();
        assert_eq!(
            event_loop.ctx.storage_writer.generation(),
            stored,
            "{TAB_STORED_RESTORE}"
        );
        assert!(
            boundaries.windows(2).all(|moved| moved[1] - moved[0] <= 1),
            "{TAB_RELOADED_RESTORE}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_controller_rewind_waited_out_holds_the_workspace_its_runtime_asks_for() {
        let (mut runtime, ctx, _, _) = scripted_tab();

        let rewound = runtime
            .control(
                |reply| SessionCommand::Rewind {
                    message: None,
                    reply,
                },
                &ctx,
            )
            .map(|restored| restored.outcome);

        assert!(
            matches!(rewound, Ok(RestoreOutcome::Rewound(_))),
            "{RUNTIME_RESTORE_UNHELD}: {rewound:?}"
        );
        runtime.handles.cancel();
    }

    #[test]
    fn a_runtime_that_writes_a_tab_reconciles_its_reverts_and_the_tab_takes_them_up() {
        let mut interrupted = None;
        let mut opening = None;
        let (runtime, ctx, _, changes) = runtime_scripted_tab(|changes, turns, ctx| {
            interrupted = Some(changes.left_unsettled(turns));
            tripwire_writer(ctx);
            let paused = ctx.storage_writer.pause();
            opening = Some((paused.passes().clone(), release_after(paused)));
        });
        let (passes, (opened, watchdog)) = opening.unwrap();
        let _ = opened.send(());
        watchdog.join().unwrap();
        let waited = !passes.is_empty();
        let stored = AppSession::load(runtime.id(), &ctx.storage).unwrap();
        ctx.storage_writer.flushed().recv().unwrap().unwrap();
        let wrote = ctx.storage_writer.generation();
        let flashed = runtime.app.status_bar.flash_text().map(str::to_owned);
        let shown = runtime.app.state.session.meta.clone();
        runtime.handles.cancel();
        let gaps =
            |meta: &SessionMeta| meta.unrecorded.iter().map(|gap| gap.at).collect::<Vec<_>>();

        assert!(!waited && wrote == 0, "{TAB_WROTE_AT_OPEN}");
        assert_eq!(changes.calls(), [Call::AbandonOpen]);
        assert!(stored.meta.pending_revert.is_some());
        assert_eq!(gaps(&stored.meta), [interrupted.unwrap()]);
        assert_eq!(shown.pending_revert, stored.meta.pending_revert);
        assert_eq!(gaps(&shown), gaps(&stored.meta));
        assert_eq!(flashed.as_deref(), Some(REVERT_ADOPTED));
    }

    /// How many items of the conversation the tab's session runs on, and how many the tab shows.
    fn active_items(runtime: &SessionRuntime) -> (usize, usize) {
        (
            runtime.handles.history.load().messages.len(),
            crate::active_session_history(&runtime.app.state.session)
                .unwrap()
                .len(),
        )
    }

    #[test]
    fn a_runtime_closed_with_a_file_revert_previewed_lets_it_go() {
        let (runtime, ctx, turns, changes) = scripted_tab();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        restore_first(
            &mut event_loop,
            Restore::Revert {
                at: turns.second_prompt.into(),
                mode: RestoreMode::Files,
            },
        );

        event_loop.sessions.remove(0).handles.close();

        assert!(changes.calls().contains(&Call::Release), "{PREVIEW_KEPT}");
    }

    /// A controller's prompt sent during the tab's own restore queues at once, and the
    /// session's turn stays held until the restore lands.
    #[test]
    fn a_prompt_sent_during_a_restore_runs_after_it() {
        let (runtime, ctx, _turns, _changes) = scripted_tab();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (reply, prompted) = ControlReply::channel();

        event_loop.start_restore(0, Restore::Rewind { message: None });
        let _ = event_loop.drain_channels().unwrap();
        event_loop.sessions[0]
            .handles
            .runtime_control()
            .request(queue_submit(LOCAL_PROMPT, reply).into())
            .unwrap();
        let queue = event_loop.sessions[0].handles.queue.clone();
        let held =
            event_loop.sessions[0].stepping() && queue.turn_held() && queue.entries().len() == 1;
        land_step(&mut event_loop);

        assert!(matches!(
            prompted.try_recv(),
            Ok(Ok(QueueAdmission {
                outcome: QueueOutcome::Queued(_),
                ..
            }))
        ));
        assert!(held, "{RAN_DURING_RESTORE}");
        let deadline = Instant::now() + REPLY_DEADLINE;
        while !queue.entries().is_empty() {
            assert!(Instant::now() < deadline, "{NEVER_RAN_AFTER_RESTORE}");
            let _ = event_loop.drain_channels().unwrap();
            if let Some(wake) = event_loop.next_wake(EVENT_POLL) {
                event_loop.handle_wake(wake).unwrap();
            }
        }
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// How the first tab hears it is to go.
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy)]
    enum Peer {
        TakeOver,
        Removal,
    }

    /// Lets the take-overs and removals the loop holds go as far as they may, their saves stored.
    #[cfg(unix)]
    fn advance_departures(event_loop: &mut EventLoop<'_>) {
        let _ = event_loop.advance_releases();
        let _ = event_loop.advance_vacates();
        let stored = event_loop.departure_saves_landed(REPLY_DEADLINE);
        assert!(stored, "{DEPARTURE_UNSAVED}");
        let _ = event_loop.advance_releases();
        let _ = event_loop.advance_vacates();
    }

    /// The first tab, agreed to leave `REMOVED_ROOT` for its removal, waiting to be told to go.
    #[cfg(unix)]
    fn agreed_to_leave(event_loop: &mut EventLoop<'_>) -> LeaveOrder {
        let (order, leave) = Leave::pair();
        let (reply, agreed) = ControlReply::channel();
        let deadline = Instant::now() + CLOSING_WITHIN;
        event_loop.sessions[0].vacate(PathBuf::from(REMOVED_ROOT), None, deadline, leave, reply);
        advance_departures(event_loop);
        assert!(matches!(agreed.try_recv(), Ok(Ok(()))), "{NEVER_AGREED}");
        order
    }

    /// A removal asking a tab's runtime to leave, as a host serving the tab asks, reaches the
    /// loop, which decides as for a removal the tab hears itself: told to go, the only tab
    /// moves to the main checkout.
    #[cfg(unix)]
    #[test]
    fn a_removal_asking_a_tabs_runtime_moves_the_tab_as_the_tab_decides() {
        let (runtime, ctx) = idle_runtime_with_context();
        let main = tempfile::tempdir().unwrap();
        let destination = main.path().to_path_buf();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let (agreed, order) = removal_asked(&mut event_loop, &destination);
        let gone = told_to_go(&mut event_loop, order);

        assert!(matches!(agreed, Ok(Ok(()))), "{NEVER_AGREED}");
        assert!(
            matches!(&gone, Some(Ok(Departed::Moved(cwd))) if *cwd == destination),
            "{gone:?}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// R-6VACATE: a removal moves the only tab to the main checkout as the tab decides, and the
    /// session works on there, whether the tab holds the session's slot or joined a session
    /// its host owns.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_removal_moves_the_session_out_wherever_it_runs(joined: bool) {
        let (runtime, ctx) = hosted_runtime(joined);
        let main = tempfile::tempdir().unwrap();
        let destination = canonical_cwd(main.path()).unwrap();
        let watcher = runtime.handles.events.subscribe();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let (agreed, order) = removal_asked(&mut event_loop, &destination);
        let gone = told_to_go(&mut event_loop, order);
        let moved = within_deadline(async {
            while let Ok(event) = watcher.recv_event_async().await {
                if let SessionEvent::Boundary(snapshot) = event
                    && snapshot.cwd.as_ref() == Some(&destination)
                {
                    return true;
                }
            }
            false
        });
        event_loop.sessions.remove(0).handles.cancel();

        assert!(matches!(agreed, Ok(Ok(()))), "{NEVER_AGREED}");
        assert!(
            matches!(&gone, Some(Ok(Departed::Moved(cwd))) if *cwd == destination),
            "{gone:?}"
        );
        assert_eq!(moved, Some(true), "{MOVE_NOT_TAKEN}");
    }

    /// R-6VACATE: a link whose policy keeps it from running shell commands refuses a removal
    /// of the worktree a joined tab's session works in, naming why, and the tab stays and
    /// takes prompts.
    #[cfg(unix)]
    #[test]
    fn a_capped_link_refuses_a_removal_for_a_joined_tab() {
        let mut host = None;
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            let serving = serving_host(ctx.storage.clone(), test_model());
            ctx.opener = joined_opener_on(&serving, Some(capped(PermissionMode::Ask)));
            host = Some(serving);
        });
        let main = tempfile::tempdir().unwrap();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let (agreed, _order) = removal_asked(&mut event_loop, main.path());

        assert!(
            matches!(&agreed, Ok(Err(ControlError::Failed(reason))) if reason.starts_with(VACATE_WORKTREE)),
            "{agreed:?}"
        );
        let tab = &event_loop.sessions[0];
        assert!(tab.vacating.is_none());
        assert!(!tab.app.being_removed);
        assert_eq!(tab.app.check_run_admission(), Ok(()));
        event_loop.sessions.remove(0).handles.cancel();
        drop(host);
    }

    /// R-6HOLD: a link whose policy keeps it from running shell commands refuses the hold a
    /// local `/cd` takes of a joined tab's session, naming why, and the process and the tab
    /// stay where they were.
    #[cfg(unix)]
    #[test]
    fn a_capped_link_refuses_a_local_cd_for_a_joined_tab() {
        let mut host = None;
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            let serving = serving_host(ctx.storage.clone(), test_model());
            ctx.opener = joined_opener_on(&serving, Some(capped(PermissionMode::Ask)));
            host = Some(serving);
        });
        let process = env::current_dir().unwrap();
        let tab = runtime.app.state.session.cwd.clone();
        let destination = tempfile::tempdir().unwrap();
        let reload = tab_roots_only(Path::new(&tab));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);

        let moved =
            event_loop.change_working_directory_now(0, canonical_cwd(destination.path()).unwrap());

        let app = &event_loop.sessions[0].app;
        assert!(!moved);
        assert!(
            app.status_bar
                .flash_text()
                .is_some_and(|flash| flash.starts_with(HOLD_TRANSITION)),
            "{:?}",
            app.status_bar.flash_text()
        );
        assert_eq!(env::current_dir().unwrap(), process);
        assert_eq!(app.state.session.cwd, tab);
        event_loop.sessions.remove(0).handles.cancel();
        drop(host);
    }

    /// A tab joined to a session its host owns, over a link that may run shell commands
    /// unless `capped_link`, whose runtime takes up nothing queued.
    #[cfg(unix)]
    fn joined_paused_runtime(capped_link: bool) -> (SessionRuntime, SpawnCtx, Arc<AcpHost>) {
        let mut host = None;
        let (runtime, ctx) = idle_runtime_configured(|ctx| {
            let serving = serving_host(ctx.storage.clone(), test_model());
            let policy = capped_link.then(|| capped(PermissionMode::Ask));
            ctx.opener = joined_opener_on(&serving, policy);
            host = Some(serving);
        });
        runtime.handles.allow_next_turn(false);
        runtime_queue(&runtime.handles).sender().set_paused(true);
        (runtime, ctx, host.unwrap())
    }

    /// A prepared prompt for `runtime`, with what a `!` command put before it and, when
    /// `with_mcp_prompt`, an MCP prompt the tab picked.
    #[cfg(unix)]
    fn prepared_with_preamble(runtime: &SessionRuntime, with_mcp_prompt: bool) -> AgentInput {
        let mut input = runtime
            .app
            .build_agent_input(&queued_message(REMOTE_PROMPT));
        input.preamble.push(Message::user(INPUT_PREAMBLE.into()));
        input.prompt = with_mcp_prompt.then(|| {
            Box::new(McpPromptRef {
                qualified_name: MCP_PROMPT.into(),
                arguments: [(INPUT_TEXT.into(), REMOTE_PROMPT.into())].into(),
            })
        });
        input
    }

    #[cfg(unix)]
    fn submit_prepared(
        runtime: &mut SessionRuntime,
        ctx: &SpawnCtx,
        input: AgentInput,
        admission: PromptAdmission,
    ) -> Result<QueueAdmission, ControlError> {
        runtime.control(
            |reply| {
                SessionCommand::Queue(QueueRequest::Submit {
                    prompt: QueuePrompt::Prepared(Box::new(input)),
                    admission,
                    controller: None,
                    plan_choice: None,
                    reply,
                })
            },
            ctx,
        )
    }

    /// R-6PREAMBLE: a joined tab's prepared prompt reaches its host with what a `!` command
    /// put before it and the MCP prompt it picked, whichever way it was admitted.
    #[cfg(unix)]
    #[test_case(PromptAdmission::Queue; "queued")]
    #[test_case(PromptAdmission::Steer; "steered")]
    #[test_case(PromptAdmission::Interrupt; "replacement")]
    fn a_joined_tabs_prepared_prompt_keeps_its_preamble_and_mcp_prompt(admission: PromptAdmission) {
        let (mut runtime, ctx, host) = joined_paused_runtime(false);
        let input = prepared_with_preamble(&runtime, true);
        let expected = input.clone();

        submit_prepared(&mut runtime, &ctx, input, admission).unwrap();

        let queued = queued_messages(&runtime);
        let [(_, input, _)] = queued.as_slice() else {
            panic!("{EXPECTED_MESSAGE}");
        };
        assert_eq!(
            serde_json::to_value(&input.preamble).unwrap(),
            serde_json::to_value(&expected.preamble).unwrap()
        );
        assert_eq!(input.prompt, expected.prompt);
        runtime.handles.cancel();
        drop(host);
    }

    /// R-6PREAMBLE: a link whose policy keeps it from running shell commands refuses a joined
    /// tab's prompt that names an MCP prompt, which the host's servers would expand, and
    /// queues one that carries only a preamble.
    #[cfg(unix)]
    #[test]
    fn a_capped_link_refuses_a_joined_tabs_mcp_prompt_but_not_its_preamble() {
        let (mut runtime, ctx, host) = joined_paused_runtime(true);
        let picked = prepared_with_preamble(&runtime, true);
        let preambled = prepared_with_preamble(&runtime, false);

        let refused = submit_prepared(&mut runtime, &ctx, picked, PromptAdmission::Queue);
        let refused_queue = queued_messages(&runtime).len();
        submit_prepared(&mut runtime, &ctx, preambled, PromptAdmission::Queue).unwrap();

        assert!(
            matches!(&refused, Err(ControlError::Failed(reason)) if reason.starts_with(RUN_MCP_PROMPT)),
            "{refused:?}"
        );
        assert_eq!(refused_queue, 0);
        let queued = queued_messages(&runtime);
        let [(_, input, _)] = queued.as_slice() else {
            panic!("{EXPECTED_MESSAGE}");
        };
        assert_eq!(input.preamble.len(), 1);
        assert!(input.prompt.is_none());
        runtime.handles.cancel();
        drop(host);
    }

    /// A side question the tab asks shows once, as the tab's own, whether the tab holds the
    /// session's slot or joined a session its host owns, where the run's start can reach the
    /// tab before the runtime's answer that it took the question.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_side_question_shows_once_as_the_tabs_own_wherever_it_runs(joined: bool) {
        let (mut runtime, ctx) = hosted_runtime(joined);
        runtime.open_session(&ctx).unwrap();
        runtime.app.start_btw(REMOTE_PROMPT.into());
        loop {
            let envelope = runtime
                .handles
                .agent_rx
                .recv_timeout(REPLY_DEADLINE)
                .expect(ASIDE_NEVER_STARTED);
            let started = matches!(
                &envelope.event,
                AgentEvent::Aside(aside) if matches!(aside.change, AsideChange::Started { .. })
            );
            drop(runtime.handle_agent(Box::new(envelope)));
            if started {
                break;
            }
        }
        smol::block_on(runtime.app.land_answers());

        let window = runtime.app.btw.window().expect(ASIDE_NOT_SHOWN).chat();
        let rows: Vec<_> = (0..window.message_count())
            .filter_map(|index| window.message_at(index))
            .collect();
        let questions: Vec<&str> = rows
            .iter()
            .filter(|row| row.role == DisplayRole::User)
            .map(|row| row.text.as_str())
            .collect();
        assert_eq!(questions, [REMOTE_PROMPT]);
        assert!(
            rows.iter()
                .all(|row| !row.text.starts_with(ASKED_FROM_PREFIX)),
            "{ASKED_ELSEWHERE}"
        );
        runtime.handles.cancel();
    }

    /// A `/compact` the tab asks compacts its session wherever it runs: a joined tab's host
    /// takes it, as the queue the tab shows runs nothing.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_compact_the_tab_asks_compacts_its_session_wherever_it_runs(joined: bool) {
        let (mut runtime, ctx) = hosted_runtime(joined);
        runtime.open_session(&ctx).unwrap();

        runtime
            .own(|reply| SessionCommand::Compact { reply }, &ctx)
            .unwrap();

        runtime.follow_until(|app| app.chats[0].last_message_text() == COMPACTION_BORDER_TEXT);
        runtime.handles.cancel();
    }

    /// R-6RESTORE: a `/clear` whose commit fails keeps the session, and a joined tab, whose
    /// host restarts no work in place, says on screen that the session's work did not restart.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_failed_clear_says_when_the_session_that_stays_did_not_restart(joined: bool) {
        let blocked = private_tempdir();
        let file = blocked.path().join(BLOCKED_STORE);
        fs::write(&file, BLOCKED_STORE).unwrap();
        let (mut runtime, ctx) = idle_runtime_configured(|ctx| {
            ctx.opener = opener_hosted(ctx.storage.clone(), test_model(), joined);
            ctx.storage_writer = Arc::new(SessionWriter::new(
                StateDir::from_path(file),
                flume::unbounded().0,
            ));
        });
        let session = runtime.id();

        let refused =
            runtime.replace_session(&ctx, App::prepare_session_reset, App::commit_session_reset);

        assert!(refused.is_err());
        assert_eq!(runtime.id(), session);
        let chat = runtime.app.main_chat();
        let said = (0..chat.message_count())
            .filter_map(|index| chat.message_at(index))
            .any(|row| row.role == DisplayRole::Error && row.text.starts_with(WORK_NOT_RESTARTED));
        assert_eq!(said, joined, "{RESTART_UNSAID}");
        runtime.handles.cancel();
    }

    /// R-6ADOPT: a mode the tab switches to while its session is settled is put in force
    /// wherever the session runs, with no prompt, and the session reads settled again.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_settled_switch_is_put_in_force_wherever_the_session_runs(joined: bool) {
        const SWITCH_NOT_IN_FORCE: &str =
            "a settled session must put the tab's switch in force and settle again";
        const SWITCH_RAN: &str = "putting a switch in force must start no run";
        let (mut runtime, ctx) = hosted_runtime(joined);
        runtime.app.state.mode = Mode::Build;
        runtime.app.state.applied_mode = Mode::Build;
        runtime.app.state.plan = PlanState::None;
        runtime.open_session(&ctx).unwrap();
        let run = runtime.app.run_id;

        runtime.app.select_mode(Mode::Plan);
        runtime.commit_selection();
        runtime.request_settled_adoption();

        let deadline = Instant::now() + REPLY_DEADLINE;
        while runtime.app.state.applied_mode != Mode::Plan || !runtime.quiescent() {
            assert!(Instant::now() < deadline, "{SWITCH_NOT_IN_FORCE}");
            smol::block_on(runtime.app.land_answers());
            let _ = runtime.sync_adopted_selection();
            runtime.request_settled_adoption();
            thread::yield_now();
        }
        assert_eq!(runtime.app.run_id, run, "{SWITCH_RAN}");
        runtime.handles.cancel();
    }

    /// R-6PLANHOST: a joined tab's session plans only in a plan file its host reads, so a pick
    /// of a plan file elsewhere is refused with why, and the tab keeps the mode it had.
    #[cfg(unix)]
    #[test]
    fn a_joined_tabs_pick_of_a_plan_off_its_host_is_refused() {
        const OFF_HOST_PLAN: &str = "/elsewhere.md";
        let (mut runtime, ctx) = hosted_runtime(true);
        runtime.app.state.mode = Mode::Build;
        runtime.app.state.applied_mode = Mode::Build;
        runtime.open_session(&ctx).unwrap();
        runtime.app.state.plan = PlanState::Ready(OFF_HOST_PLAN.into());

        runtime.app.select_mode(Mode::Plan);
        runtime.commit_selection();
        smol::block_on(runtime.app.land_answers());

        assert_eq!(runtime.app.state.mode, Mode::Build);
        assert!(
            runtime
                .app
                .status_bar
                .flash_text()
                .is_some_and(|flash| flash.ends_with(PLAN_NOT_ON_HOST)),
            "{:?}",
            runtime.app.status_bar.flash_text()
        );
        runtime.handles.cancel();
    }

    /// R-6PLANHOST: a joined tab plans in the plan file its host's session plans in without
    /// naming it, so a link whose policy keeps it from running shell commands, and so from
    /// naming a plan file, still queues the tab's prompts in plan mode.
    #[cfg(unix)]
    #[test]
    fn a_capped_link_queues_a_joined_tabs_prompt_in_its_hosts_plan() {
        const NOT_IN_HOST_PLAN: &str = "the joined tab must plan in its host's plan file";
        let (mut runtime, ctx, host) = joined_paused_runtime(true);
        runtime.app.state.mode = Mode::Build;
        runtime.app.state.applied_mode = Mode::Build;
        runtime.app.state.plan = PlanState::None;

        runtime.app.select_mode(Mode::Plan);
        runtime.commit_selection();
        let deadline = Instant::now() + REPLY_DEADLINE;
        while !matches!(runtime.app.state.plan.target(), Some(PlanTarget::Local(_))) {
            assert!(Instant::now() < deadline, "{NOT_IN_HOST_PLAN}");
            smol::block_on(runtime.app.land_answers());
            thread::yield_now();
        }
        let input = runtime
            .app
            .build_agent_input(&queued_message(REMOTE_PROMPT));
        let queued = submit_prepared(&mut runtime, &ctx, input, PromptAdmission::Queue);

        assert!(queued.is_ok(), "{queued:?}");
        assert_eq!(queued_messages(&runtime).len(), 1);
        runtime.handles.cancel();
        drop(host);
    }

    /// R-6TAKEOVER: a take-over moves a session that runs here to the server that asked. A
    /// joined tab's session already runs on its host, so the take-over is refused with why, and
    /// the tab stays open.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_take_over_moves_only_a_session_that_runs_here(joined: bool) {
        let (runtime, ctx) = hosted_runtime(joined);
        let other = ctx
            .spawn_fresh_runtime(&runtime.app.state.session, None)
            .unwrap();
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime, other], ctx, reload);

        let taken = take_over_first(&mut event_loop);
        advance_departures(&mut event_loop);
        let answered = within_deadline(taken.recv_async());

        if joined {
            assert_eq!(answered, Some(Ok(Err(RELEASE_JOINED.into()))));
            assert_eq!(event_loop.sessions.len(), 2);
        } else {
            assert!(matches!(answered, Some(Ok(Ok(_)))), "{answered:?}");
            assert_eq!(event_loop.sessions.len(), 1, "{NEVER_LEFT}");
        }
        for runtime in event_loop.sessions.drain(..) {
            runtime.handles.cancel();
        }
    }

    /// Has a removal ask the first tab's runtime to leave `REMOVED_ROOT` for `destination`, as
    /// a host serving the tab asks, and the loop take it up until the tab answered whether it
    /// agrees.
    #[cfg(unix)]
    fn removal_asked(
        event_loop: &mut EventLoop<'_>,
        destination: &Path,
    ) -> (Result<Result<(), ControlError>, TryRecvError>, LeaveOrder) {
        let (order, leave) = Leave::pair();
        let (reply, agreed) = ControlReply::channel();
        event_loop.sessions[0]
            .handles
            .forward(SessionCommand::Vacate {
                root: PathBuf::from(REMOVED_ROOT),
                destination: Some(destination.to_path_buf()),
                deadline: Instant::now() + CLOSING_WITHIN,
                leave,
                reply,
            });
        let ask = loop {
            match event_loop
                .next_wake(REPLY_DEADLINE)
                .expect(NEVER_HANDED_BACK)
            {
                Wake::Vacate(ask) => break ask,
                wake => event_loop.handle_wake(wake).unwrap(),
            }
        };
        event_loop.handle_wake(Wake::Vacate(ask)).unwrap();
        advance_departures(event_loop);
        (agreed.try_recv(), order)
    }

    /// Tells the first tab, agreed to leave, to go, and answers how it left.
    #[cfg(unix)]
    fn told_to_go(
        event_loop: &mut EventLoop<'_>,
        order: LeaveOrder,
    ) -> Option<Result<Departed, ControlError>> {
        let gone = order.go();
        let _ = event_loop.advance_vacates();
        event_loop.sessions[0].wait_held(REPLY_DEADLINE);
        let _ = event_loop.advance_vacates();
        within_deadline(gone)
    }

    /// A take-over of the first tab another process asks for now, answered on the receiver.
    #[cfg(unix)]
    fn take_over_first(
        event_loop: &mut EventLoop<'_>,
    ) -> flume::Receiver<Result<Option<i64>, String>> {
        let deadline = SystemTime::now() + REPLY_DEADLINE;
        let id = event_loop.sessions[0].id();
        let (request, taken) = ReleaseRequest::new(id, ReleaseWhen::Now, deadline);
        event_loop.hear_release(request);
        taken
    }

    #[cfg(unix)]
    fn within_deadline<T>(answer: impl Future<Output = T>) -> Option<T> {
        future::block_on(future::or(async { Some(answer.await) }, async {
            Timer::after(REPLY_DEADLINE).await;
            None
        }))
    }

    /// A take-over or a removal waits for the restore, which the runtime stores before it
    /// answers, and then closes the tab.
    #[cfg(unix)]
    #[test_case(Peer::TakeOver ; "take_over")]
    #[test_case(Peer::Removal ; "removal")]
    fn a_tab_restoring_stays_until_its_restore_lands(peer: Peer) {
        let (runtime, ctx, turns, changes) = scripted_tab();
        let other = ctx
            .spawn_fresh_runtime(&runtime.app.state.session, None)
            .unwrap();
        let (reply, restored) = ControlReply::channel();
        let request = Asked::Revert.request(&turns, reply);
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime, other], ctx, reload);
        let order = matches!(peer, Peer::Removal).then(|| agreed_to_leave(&mut event_loop));
        let (returned, watchdog) = release_after(changes.hold.hold());

        event_loop.start_own(0, request);
        let taken = order.is_none().then(|| take_over_first(&mut event_loop));
        let gone = order.map(LeaveOrder::go);
        advance_departures(&mut event_loop);
        let stayed = event_loop.sessions.len() == 2 && event_loop.sessions[0].stepping();
        let _ = returned.send(());

        assert!(!watchdog.join().unwrap(), "{RESTORE_STALLED}");
        assert!(stayed, "{LEFT_MID_STEP}");
        land_step(&mut event_loop);
        assert_eq!(
            restored.try_recv().unwrap().unwrap().outcome,
            RestoreOutcome::Preview
        );
        advance_departures(&mut event_loop);
        if let Some(taken) = taken {
            assert!(matches!(
                within_deadline(taken.recv_async()),
                Some(Ok(Ok(_)))
            ));
            assert_eq!(event_loop.sessions.len(), 1, "{NEVER_LEFT}");
        }
        if let Some(gone) = gone {
            assert_eq!(event_loop.sessions.len(), 1, "{NEVER_LEFT}");
            assert!(matches!(within_deadline(gone), Some(Ok(Departed::Closed))));
        }
        for runtime in event_loop.sessions.drain(..) {
            runtime.handles.cancel();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tab_moving_to_a_remote_directory_is_taken_over_once_it_moved() {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let other = ctx
            .spawn_fresh_runtime(&runtime.app.state.session, None)
            .unwrap();
        let target = remote_rebind_target(&mut runtime, &mut ctx);
        let id = runtime.id();
        let (release, gate) = flume::bounded::<()>(0);
        runtime.handles.wrap_control(|runtime| {
            Arc::new(Gated {
                runtime,
                gate,
                held: rebinds,
            })
        });
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime, other], ctx, reload);
        let (returned, watchdog) = release_after(release);

        event_loop.handle_wake(resolved(&target)).unwrap();
        let taken = take_over_first(&mut event_loop);
        advance_departures(&mut event_loop);
        let stayed = event_loop.sessions.len() == 2 && event_loop.sessions[0].stepping();
        let _ = returned.send(());

        assert!(!watchdog.join().unwrap(), "{CD_STALLED}");
        assert!(stayed, "{LEFT_MID_STEP}");
        land_step(&mut event_loop);
        assert_moved(&event_loop.sessions[0]);
        advance_departures(&mut event_loop);
        assert_eq!(event_loop.sessions.len(), 1, "{NEVER_LEFT}");
        assert_ne!(event_loop.sessions[0].id(), id);
        assert!(matches!(
            within_deadline(taken.recv_async()),
            Some(Ok(Ok(_)))
        ));
        event_loop.sessions.remove(0).handles.cancel();
    }

    #[test]
    fn a_push_during_a_workspace_rebind_keeps_the_tab_where_it_is() {
        let (runtime, ctx) = held_runtime();
        let mut sessions = vec![runtime];
        let transitions = prepare_workspace_rebind(&sessions, &[0]).unwrap();
        let runtime = &mut sessions[0];
        let run_id = runtime.app.run_id;
        let cwd = runtime.app.state.session.cwd.clone();
        let (reply, pushed) = ControlReply::channel();
        runtime
            .handles
            .runtime_control()
            .request(queue_submit(REMOTE_PROMPT, reply).into())
            .unwrap();
        let outcome = runtime
            .follow_until_answered(&pushed, &ctx)
            .unwrap()
            .outcome;

        let rebound = runtime.apply_prepared_workspace_rebind(
            WorkspaceRebindTarget::Local {
                cwd: TempDir::new().unwrap().path().to_path_buf(),
                permissions: PermissionsConfig::default(),
            },
            &transitions[0],
            &ctx,
        );

        assert!(matches!(outcome, QueueOutcome::Queued(_)), "{outcome:?}");
        assert!(
            matches!(&rebound, Err(ControlError::Failed(reason)) if reason == CWD_BUSY_ERR),
            "{rebound:?}"
        );
        assert_eq!(runtime.app.run_id, run_id);
        assert_eq!(runtime.app.state.session.cwd, cwd);
        let texts: Vec<_> = queued_messages(runtime)
            .into_iter()
            .map(|(_, input, _)| input.message)
            .collect();
        assert_eq!(texts, [REMOTE_PROMPT]);
        drop(transitions);
        for session in sessions {
            session.handles.cancel();
        }
    }

    #[test]
    fn a_workspace_rebind_moves_its_tab_and_leaves_the_process_where_it_is() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let destination = tempfile::tempdir().unwrap();
        let process_cwd = env::current_dir().unwrap();
        runtime
            .own(
                |reply| SessionCommand::Transition {
                    transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                        cwd: destination.path().to_path_buf(),
                        permissions: PermissionsConfig::default(),
                    })),
                    reply,
                },
                &ctx,
            )
            .unwrap();
        assert_eq!(
            Path::new(&runtime.app.state.session.cwd),
            destination.path()
        );
        assert_eq!(
            runtime.app.permissions.project_cwd(),
            destination.path().canonicalize().unwrap()
        );
        assert_eq!(env::current_dir().unwrap(), process_cwd);
        runtime.handles.cancel();
    }

    #[test_case(true ; "the_process_moves_too")]
    #[test_case(false ; "only_the_tab_moves")]
    fn a_rebind_moves_the_tab_onto_its_new_roots_servers(process_moves: bool) {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let destination = tempfile::tempdir().unwrap();
        let destination = destination.path().canonicalize().unwrap();
        let previous = Arc::downgrade(&runtime.mcp);
        if process_moves {
            ctx.mcp = ctx.mcp_for(&destination);
        }

        runtime
            .own(
                |reply| SessionCommand::Transition {
                    transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                        cwd: destination.clone(),
                        permissions: PermissionsConfig::default(),
                    })),
                    reply,
                },
                &ctx,
            )
            .unwrap();

        let servers = ctx.root_mcps.acquire(&destination, |_| unreachable!());
        assert!(Arc::ptr_eq(&runtime.mcp, &servers));
        assert_eq!(Arc::ptr_eq(&ctx.mcp, &servers), process_moves);
        assert_eq!(previous.upgrade().is_none(), process_moves);
        runtime.handles.cancel();
    }

    #[test]
    fn a_controllers_mcp_command_right_after_a_cd_reaches_the_new_roots_servers() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let destination = tempfile::tempdir().unwrap();
        let destination = destination.path().canonicalize().unwrap();
        let disabled = RawServerConfig {
            enabled: false,
            timeout: DEFAULT_TIMEOUT_MS,
            transport: RawTransport::Stdio(RawStdioFields {
                command: Vec::new(),
                environment: HashMap::new(),
            }),
        };
        let mcp = start_with_config(McpConfig {
            mcp: HashMap::from([(MCP_SERVER.to_owned(), disabled)]),
            ..McpConfig::default()
        })
        .unwrap();
        let _servers = ctx.root_mcps.acquire(&destination, |root| {
            RootMcp::new(Some(mcp.clone()), McpConfigErrors::new(root.to_path_buf()))
        });

        runtime
            .control(
                |reply| SessionCommand::Transition {
                    transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                        cwd: destination.clone(),
                        permissions: PermissionsConfig::default(),
                    })),
                    reply,
                },
                &ctx,
            )
            .unwrap();
        runtime
            .control(
                |reply| SessionCommand::Mcp {
                    command: McpCommand::Toggle {
                        server: MCP_SERVER.into(),
                        enabled: true,
                    },
                    reply,
                },
                &ctx,
            )
            .unwrap();

        smol::block_on(mcp.shutdown());
        let status = mcp
            .reader()
            .load()
            .infos
            .iter()
            .find(|info| info.name == MCP_SERVER)
            .map(|info| info.status.clone());
        assert!(matches!(status, Some(McpServerStatus::Failed(_))));
        runtime.handles.cancel();
    }

    #[test_case(false; "idle_kickoff")]
    #[test_case(true; "deferred_kickoff")]
    fn goal_control_uses_native_admission_and_kickoff_timing(deferred: bool) {
        let (mut runtime, ctx, _script) = if deferred {
            let (runtime, ctx, script) = running_runtime();
            (runtime, ctx, Some(script))
        } else {
            let (runtime, ctx) = held_runtime();
            (runtime, ctx, None)
        };
        let before = runtime.app.run_id;

        let result = runtime.control(
            |reply| {
                SessionCommand::Goal(GoalRequest::Set {
                    condition: GOAL_CONDITION.into(),
                    reply,
                })
            },
            &ctx,
        );

        assert_eq!(
            result.unwrap(),
            if deferred {
                GoalAdmission::Pending
            } else {
                GoalAdmission::Started { run_id: before + 1 }
            }
        );
        runtime.follow_until(|app| app.state.goal.snapshot().is_some());
        let goal = runtime.app.state.goal.snapshot().unwrap();
        assert_eq!(goal.condition.as_ref(), GOAL_CONDITION);
        assert_eq!(goal.kickoff_pending, deferred);
        let queued = queued_messages(&runtime);
        if deferred {
            assert!(queued.is_empty());
            assert_eq!(runtime.app.run_id, before);
        } else {
            let [(_, input, _)] = queued.as_slice() else {
                panic!("{EXPECTED_GOAL_KICKOFF}")
            };
            assert_eq!(input.message, GOAL_CONDITION);
            assert!(input.preamble.iter().any(|message| {
                message
                    .first_text_content()
                    .is_some_and(|text| text.contains(GOAL_CONDITION))
            }));
        }
        runtime.handles.cancel();
    }

    #[test]
    fn goal_control_plan_refusal_keeps_the_existing_goal() {
        let (mut runtime, ctx, _script) = running_runtime();
        runtime
            .control(
                |reply| {
                    SessionCommand::Goal(GoalRequest::Set {
                        condition: PREVIOUS_GOAL.into(),
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap();
        runtime.follow_until(|app| {
            app.state.goal.active_condition().as_deref() == Some(PREVIOUS_GOAL)
        });
        runtime
            .control(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();

        assert!(matches!(
            runtime.control(
                |reply| SessionCommand::Goal(GoalRequest::Set {
                    condition: GOAL_CONDITION.into(),
                    reply
                }),
                &ctx
            ),
            Ok(GoalAdmission::Refused(QueueRefusal::PlanChoice))
        ));
        assert_eq!(
            runtime.app.state.goal.active_condition().as_deref(),
            Some(PREVIOUS_GOAL)
        );
        assert!(queued_messages(&runtime).is_empty());
        runtime.handles.cancel();
    }

    #[test]
    fn autopilot_control_owns_its_goal_and_clear_relinquishes_only_ownership() {
        let (mut runtime, ctx, _script) = running_runtime();
        assert!(matches!(
            runtime.control(
                |reply| SessionCommand::Autopilot {
                    request: AutopilotRequest::Engage {
                        goal: Some(GOAL_CONDITION.into())
                    },
                    reply
                },
                &ctx
            ),
            Ok(AutopilotReceipt {
                engaged: true,
                goal: Some(GoalAdmission::Pending)
            })
        ));
        runtime.follow_until(|app| app.state.autopilot.owns_goal());
        assert!(queued_messages(&runtime).is_empty());
        assert_eq!(
            runtime
                .control(
                    |reply| SessionCommand::Goal(GoalRequest::Clear { reply }),
                    &ctx
                )
                .unwrap(),
            Some(GOAL_CONDITION.into())
        );
        runtime.follow_until(|app| !app.state.autopilot.owns_goal());
        assert!(runtime.app.state.autopilot.is_engaged());
        assert!(matches!(
            runtime.control(
                |reply| SessionCommand::Goal(GoalRequest::Clear { reply }),
                &ctx
            ),
            Ok(None)
        ));
        assert!(matches!(
            runtime.control(
                |reply| SessionCommand::Autopilot {
                    request: AutopilotRequest::Stop {
                        by: caudra_storage::autopilot::AutopilotStopper::Command,
                    },
                    reply
                },
                &ctx
            ),
            Ok(AutopilotReceipt {
                engaged: false,
                goal: None
            })
        ));
        runtime.handles.cancel();
    }

    #[test_case(false; "guide")]
    #[test_case(true; "interrupt")]
    fn task_guidance_control_updates_the_native_task_queue_and_turn(interrupt: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (queue, receiver) = steering_queue();
        let (trigger, turn) = CancelToken::new();
        receiver.arm(trigger);
        let published = runtime_events(&runtime.handles).publish(Envelope {
            event: AgentEvent::TextDelta {
                text: INPUT_TEXT.into(),
            },
            subagent: Some(SubagentInfo {
                parent_tool_use_id: LIVE_TASK.into(),
                task_id: LIVE_TASK.into(),
                name: LIVE_TASK.into(),
                prompt: None,
                model: None,
                thinking: None,
                fast: false,
                steer_tx: Some(queue.clone()),
                control: None,
            }),
            task: None,
            workflow: None,
            run_id: runtime.app.run_id,
        });
        assert!(published.is_ok());

        let receipt = runtime
            .own(
                |reply| SessionCommand::GuideTask {
                    task_id: LIVE_TASK.into(),
                    message: queued_message(REMOTE_PROMPT),
                    interrupt,
                    reply,
                },
                &ctx,
            )
            .unwrap();
        assert_eq!(
            receipt,
            TaskGuideReceipt {
                task_id: LIVE_TASK.into(),
                state: TaskGuideState::LiveSubagent,
            }
        );

        let entries = queue.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, REMOTE_PROMPT);
        assert_eq!(
            entries[0].admission,
            if interrupt {
                PromptAdmission::Interrupt
            } else {
                PromptAdmission::Steer
            }
        );
        assert_eq!(turn.is_cancelled(), interrupt);
        smol::block_on(async {
            loop {
                let envelope = runtime.handles.agent_rx.recv_async().await.unwrap();
                let guided = matches!(envelope.event, AgentEvent::TaskGuidanceQueued { .. });
                drop(runtime.handle_agent(Box::new(envelope)));
                if guided {
                    break;
                }
            }
        });
        runtime.app.focus_task(LIVE_TASK).unwrap();
        assert!(crate::app::tests::rendered(&mut runtime.app).contains(REMOTE_PROMPT));
        runtime.handles.cancel();
    }

    #[test_case(false; "guide_unknown_task")]
    #[test_case(true; "interrupt_unknown_task")]
    fn task_guidance_refusal_does_not_enqueue_main_input(interrupt: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let guided = runtime.control(
            |reply| SessionCommand::GuideTask {
                task_id: LIVE_TASK.into(),
                message: queued_message(REMOTE_PROMPT),
                interrupt,
                reply,
            },
            &ctx,
        );
        assert!(matches!(
            guided,
            Err(ControlError::Guide(GuideError::UnknownTask(task))) if task == LIVE_TASK
        ));
        assert!(runtime.handles.queue.sender().is_empty());
        runtime.handles.cancel();
    }

    /// A kill the tab asked for before it stopped the session must not reach a task the stop
    /// left behind.
    #[test]
    fn a_tab_task_request_goes_stale_once_the_tab_stops_the_session() {
        let (mut runtime, _ctx) = idle_runtime_with_context();
        let tasks = smol::block_on(BackgroundTasks::spawn(
            runtime.app.storage.clone(),
            runtime.app.state.session.id,
        ))
        .unwrap();
        runtime.app.background = Some(tasks.clone());
        let future = runtime.app.task_operation(
            TaskTarget {
                task_id: LIVE_TASK.into(),
                invocation_id: LIVE_TASK.into(),
                generation: tasks.generation(),
            },
            TaskOperation::Kill,
        );
        runtime.handles.cancels.cancel(CancelTarget::Current);

        assert!(matches!(
            smol::block_on(future),
            Err(ControlError::StaleTask)
        ));
        smol::block_on(tasks.shutdown()).unwrap();
        runtime.handles.cancel();
    }

    /// A launch, an archive or a save holds the task runtime's gate, and a kill waits for it.
    /// The task is of a newer generation, so the runtime refuses the kill once it takes it up.
    #[test]
    fn a_native_task_kill_never_waits_on_the_task_runtime() {
        let (mut runtime, _ctx) = idle_runtime_with_context();
        let tasks = smol::block_on(BackgroundTasks::spawn(
            runtime.app.storage.clone(),
            runtime.app.state.session.id,
        ))
        .unwrap();
        tasks.insert_record_for_test(TaskRecord {
            payload: Default::default(),
            owner: Default::default(),
            created_at: 1,
            updated_at: 1,
            sequence: 1,
            task_id: LIVE_TASK.into(),
            invocation_id: LIVE_TASK.into(),
            root_call_id: LIVE_TASK.into(),
            generation: tasks.generation() + 1,
            state: SETTLED_STATE.into(),
            background: true,
            receipt_accepted: false,
            mode: SETTLED_MODE.into(),
            request: Value::Null,
            outcome: None,
            output_ref: None,
            spec: Value::Null,
            events: Vec::new(),
        });
        let mut resources = SessionReadResources::clone(&runtime.handles.read_resources.load());
        resources.background = Some(tasks.clone());
        runtime.handles.read_resources.replace(Arc::new(resources));
        runtime.app.background = Some(tasks.clone());
        let gate = smol::block_on(tasks.workflow_admission()).unwrap();
        let (returned, finished) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let stalled = finished.recv_timeout(REPLY_DEADLINE).is_err();
            drop(gate);
            stalled
        });

        runtime.cancel_task(LIVE_TASK.into());
        let _ = returned.send(());

        assert!(!watchdog.join().unwrap(), "{KILL_STALLED}");
        smol::block_on(runtime.app.flush_task_controls());
        let task = tasks.resident_status(LIVE_TASK).unwrap();
        let refusal = smol::block_on(
            runtime
                .app
                .task_operation(TaskTarget::from(&task), TaskOperation::Kill),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            runtime.app.status_bar.flash_text(),
            Some(refusal.as_str()),
            "{KILL_REFUSAL_SHOWN}"
        );
        runtime.handles.cancel();
    }

    fn queued_message(text: &str) -> QueuedMessage {
        QueuedMessage {
            text: text.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        }
    }

    /// The generation the tab's session queue tags what is queued now with.
    fn generation(runtime: &SessionRuntime) -> u64 {
        runtime.handles.queue.generations().current()
    }

    fn queue_runtime() -> (SessionRuntime, SpawnCtx, shared_queue::QueueReceiver) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let receiver = own_queue(&mut runtime);
        runtime.app.status = Status::Streaming;
        (runtime, ctx, receiver)
    }

    /// A tab whose runtime keeps its own queue, holding its next turn as a streaming tab does,
    /// for a pin of what another controller reaches through that runtime.
    fn held_runtime() -> (SessionRuntime, SpawnCtx) {
        let (runtime, ctx) = idle_runtime_with_context();
        runtime.handles.allow_next_turn(false);
        (runtime, ctx)
    }

    /// A tab whose runtime takes up nothing queued, as a controller's pause holds it, so what
    /// a test queues stays where it put it.
    fn paused_runtime() -> (SessionRuntime, SpawnCtx) {
        let (runtime, ctx) = held_runtime();
        runtime_queue(&runtime.handles).sender().set_paused(true);
        (runtime, ctx)
    }

    /// A tab whose runtime runs each prompt it takes up on a provider that holds the run until
    /// the script answers it.
    fn gated_runtime() -> (SessionRuntime, SpawnCtx, BtwScript) {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let (provider, script) = gated_provider();
        runtime.handles.model_slot.store(Arc::new(ModelSlot {
            model: runtime.app.state.model.clone(),
            provider,
            home: None,
        }));
        runtime.app.state.mode = Mode::Build;
        runtime.app.state.applied_mode = Mode::Build;
        ctx.config.generate_titles = false;
        runtime.open_session(&ctx).unwrap();
        (runtime, ctx, script)
    }

    /// [`gated_runtime`] in the middle of a run of the tab's own prompt.
    fn running_runtime() -> (SessionRuntime, SpawnCtx, BtwScript) {
        let (mut runtime, ctx, script) = gated_runtime();
        runtime
            .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
            .unwrap();
        script
            .requests
            .recv_timeout(REPLY_DEADLINE)
            .expect(NO_RUN_STARTED);
        (runtime, ctx, script)
    }

    /// Waits until the tab shows the queue whoever runs its session holds: at once in place,
    /// and once the host's listing reached a joined tab's copy.
    fn queue_agrees(runtime: &SessionRuntime) {
        let held = runtime_queue(&runtime.handles);
        let deadline = Instant::now() + REPLY_DEADLINE;
        while runtime.app.queue.snapshot_entries() != held.entries()
            || runtime.app.queue.delivery() != held.sender().delivery()
            || runtime.app.queue.remote.as_ref().is_some_and(|copy| {
                copy.host_listing().map_or(0, |listing| listing.revision)
                    != held.sender().revision().get()
            })
        {
            assert!(Instant::now() < deadline, "{QUEUE_DISAGREED}");
            thread::yield_now();
        }
    }

    /// The revision of the queue whoever runs the tab's session holds, which its controllers
    /// name.
    fn queue_revision(runtime: &SessionRuntime) -> u64 {
        runtime_queue(&runtime.handles).sender().revision().get()
    }

    /// The messages waiting in the tab's session queue for its runtime, in order, with who
    /// queued each.
    fn queued_messages(
        runtime: &SessionRuntime,
    ) -> Vec<(QueueItemId, AgentInput, Option<Controller>)> {
        runtime_queue(&runtime.handles)
            .sender()
            .entries(|id, item, _| match item {
                QueueItem::Message {
                    input, controller, ..
                } => Some((id, (**input).clone(), controller.clone())),
                QueueItem::Compact { .. } => None,
            })
            .into_iter()
            .flatten()
            .collect()
    }

    /// Gives `runtime` a queue of the test's own in place of its runtime's.
    fn own_queue(runtime: &mut SessionRuntime) -> shared_queue::QueueReceiver {
        let (queue, receiver) = shared_queue::queue();
        runtime.app.queue.set_shared(queue.clone());
        runtime.handles.queue = queue;
        receiver
    }

    /// Another controller's prompt or compaction in a session a tab hosts, under an id the
    /// conversation holds or an entry still waiting has, is refused as a headless session
    /// refuses it.
    #[test_case(true, false ; "a_prompt_naming_a_stored_message")]
    #[test_case(true, true ; "a_compaction_naming_a_stored_message")]
    #[test_case(false, false ; "a_prompt_naming_a_waiting_message")]
    #[test_case(false, true ; "a_compaction_naming_a_waiting_message")]
    fn a_controller_submission_naming_a_known_message_is_refused(stored: bool, compaction: bool) {
        const COMPACTION_UNLISTED: &str = "the tab must list the compaction its runtime queued";
        let (runtime, ctx) = paused_runtime();
        let mut runtime = Box::new(runtime);
        let items = History::new(vec![Message::user(REMOTE_PROMPT.into())]).into_items();
        let message = items[0].group_id;
        let controller = Controller {
            id: ControllerId::generate(),
            label: EARLIER_TITLE.into(),
        };
        if stored {
            runtime_stored_history(&runtime.handles).store(Arc::new(HistorySnapshot::new(items)));
        } else {
            runtime_queue(&runtime.handles)
                .compact(Some(message), Some(controller.clone()))
                .unwrap();
            follow_until(
                &mut runtime,
                |runtime| !runtime.app.queue.snapshot_entries().is_empty(),
                COMPACTION_UNLISTED,
            );
        }
        let waiting = runtime.app.queue.snapshot_entries();
        let mut input = runtime
            .app
            .build_agent_input(&queued_message(REMOTE_PROMPT));
        input.message_id = Some(message);

        let admission = runtime
            .control(
                |reply| {
                    SessionCommand::Queue(if compaction {
                        QueueRequest::Compact {
                            message_id: message,
                            controller,
                            reply,
                        }
                    } else {
                        QueueRequest::Submit {
                            prompt: QueuePrompt::Prepared(Box::new(input)),
                            admission: PromptAdmission::Queue,
                            controller: Some(controller),
                            plan_choice: None,
                            reply,
                        }
                    })
                },
                &ctx,
            )
            .unwrap();

        let error = if stored {
            STORED_MESSAGE_ERR
        } else {
            PENDING_MESSAGE_ERR
        };
        assert!(
            matches!(
                &admission.outcome,
                QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(detail))
                    if *detail == format!("{error}: {message}")
            ),
            "{:?}",
            admission.outcome
        );
        assert_eq!(runtime.app.queue.snapshot_entries(), waiting);
    }

    #[test_case(false; "claim")]
    #[test_case(true; "withdraw")]
    fn controlled_compact_admission_preserves_owner_queue_identity(withdraw: bool) {
        let (runtime, ctx) = paused_runtime();
        let mut runtime = Box::new(runtime);
        let generation = generation(&runtime);
        let controller = Controller {
            id: ControllerId::generate(),
            label: EARLIER_TITLE.into(),
        };
        let message_id = MessageId::generate();
        let receipt = runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::Compact {
                        message_id,
                        controller: controller.clone(),
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap();
        let entries = runtime.app.queue.snapshot_entries();
        let QueueOutcome::Queued(receipt) = receipt.outcome else {
            panic!("expected queued compact receipt");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(receipt.id, entries[0].id);
        assert_eq!(receipt.position, 1);
        assert_eq!(entries[0].message_id, Some(message_id));
        assert_eq!(entries[0].controller, Some(controller.clone()));
        assert_eq!(entries[0].lane, QueueLane::Compact);
        if withdraw {
            let removed = runtime
                .control(
                    |reply| {
                        SessionCommand::Queue(QueueRequest::WithdrawController {
                            controller: controller.id,
                            reply,
                        })
                    },
                    &ctx,
                )
                .unwrap();
            assert_eq!(removed.removed.len(), 1);
            assert_eq!(removed.removed[0].id, receipt.id);
            assert_eq!(removed.removed[0].message_id, Some(message_id));
            assert!(runtime.handles.queue.sender().is_empty());
        } else {
            let queued = runtime
                .handles
                .queue
                .sender()
                .entries(|id, item, _| match item {
                    QueueItem::Compact {
                        message_id,
                        controller,
                        run_id,
                    } => Some((id, *message_id, controller.clone(), *run_id)),
                    QueueItem::Message { .. } => None,
                });
            let [Some((id, actual_message, actual_controller, run_id))] = queued.as_slice() else {
                panic!("expected identified compact queue entry");
            };
            assert_eq!(*id, receipt.id);
            assert_eq!(*actual_message, Some(message_id));
            assert_eq!(*actual_controller, Some(controller));
            assert_eq!(*run_id, generation);
        }
        runtime.handles.cancel();
    }

    #[cfg(unix)]
    mod published_tab {
        use std::future::Future;
        use std::os::unix::net::UnixStream;
        use std::panic::Location;
        use std::sync::Arc;

        use caudra_acp::{AcpHost, TabOpen};
        use caudra_agent::permissions::PermissionAnswer;
        use caudra_agent::session::SessionEvent;
        use caudra_agent::session::control::{
            AsideRequest, CancelOutcome, CancelTarget, ControlCapabilities, ControlError,
            Controller, QueueRequest, SessionCommand, Transition, TransitionReceipt,
            WorkspaceRebindTarget,
        };
        use caudra_agent::tools::PermissionScopes;
        use caudra_agent::types::{Answerer, AskedQuestion, HOST_EVENT_RUN_ID, QuestionEvent};
        use caudra_agent::{
            AgentEvent, AgentMode, CancelToken, DoneReason, Envelope, SubagentInfo, steering_queue,
        };
        use caudra_config::{Feature, PermissionsConfig, ToolKey};
        use caudra_providers::{
            ContentBlock, Message, Role, StopReason, StreamResponse, TokenUsage,
        };
        use caudra_storage::id::{ItemId, MessageId};
        use caudra_storage::sessions::PermissionMode;
        use caudra_storage::usage_ledger::LedgerPurpose;
        use caudra_workflow::{LaunchRequest, WorkflowRequest, WorkflowResponse};
        use crossterm::event::KeyCode;
        use futures_lite::{
            future,
            io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        };
        use serde_json::{Value, json};
        use smol::{Async, Timer};
        use test_case::test_case;

        use crate::agent::{ModelSlot, Settings};
        use crate::app::App;
        use crate::app::tests::{BtwScript, btw_reply, gated_provider};
        use crate::components::permission_prompt::PermissionDecision;
        use crate::components::{Action, Overlay};
        use crate::event_loop::CWD_BUSY_ERR;
        use crate::event_loop::control::PROFILE_BUSY;
        use crate::event_loop::linked::tests::{Served, hub_tab_opened, published, served_ids};
        use crate::inline_image::tests::png_source;
        use crate::test_host::{
            runtime_answers, runtime_cancels, runtime_events, runtime_history, runtime_permissions,
            runtime_subagent_cancels,
        };

        use super::{
            EDITED_PROMPT, GOAL_CONDITION, HISTORY_REPLY, INPUT_TEXT, LIVE_TASK, LOCAL_PROMPT,
            LoadProgress, Mode, Msg, NO_REPLACEMENT, OTHER_TASK, REMOTE_PROMPT, REPLY_DEADLINE,
            SessionRuntime, SessionTab, SpawnCtx, Status, gated_runtime, idle_runtime_with_context,
            key, own_queue, queue_agrees, queue_revision, queue_runtime, queue_submit,
            queued_message, stored_runtime_prepared,
        };

        const INITIALIZE: u64 = 1;
        const LOAD: u64 = 2;
        const PROMPT: u64 = 3;
        const LIST: u64 = 4;
        const CANCEL: u64 = 5;
        const MAX_LINE: usize = 1024 * 1024;
        const MARKER: &str = "queue identity barrier";
        const OTHER_PROFILE: &str = "published-profile";
        const DEADLINE: &str = "published tab fixture did not settle";
        const NOT_A_FORK: &str = "the host asked for a tab that is not a fork";
        const END_TURN: &str = "end_turn";
        const CANCELLED: &str = "cancelled";
        const CONTROL: u64 = 20;
        const COMPACT: u64 = 21;
        const FORK: u64 = 22;
        const MISSING_METHOD: i64 = -32601;
        const FEATURE_TITLE: &str = "controlled through ACP";
        const ASIDE: u64 = 23;
        const SECOND_PROMPT: u64 = 24;
        const SECOND_REMOTE: &str = "second remote prompt";
        const SCRIPTED_REPLY: &str = "scripted owner answer";
        const NO_BOUNDARY: &str = "the session never took up the boundary";
        const QUESTION: &str = "which configuration should this session use?";
        const PRIVATE_REPLY: &str = "private configuration answer";
        const LOSING_REPLY: &str = "late losing answer";
        const QUESTION_METHOD: &str = "_caudra/question";
        const QUESTION_RESOLVED: &str = "_caudra/question/resolved";
        const PERMISSION_METHOD: &str = "session/request_permission";
        const PERMISSION_RESOLVED: &str = "_caudra/permission/resolved";
        const REQUEST_RESOLVED: &str = "_caudra/request/resolved";
        const REQUEST_CANCELLED: &str = "$/cancel_request";
        const PERMISSION_ID: &str = "race-approval";
        const PERMISSION_COMMAND: &str = "cargo test";
        const CONTROLLER_PREFIX: &str = "ACP ";
        const BOUNDARY: &str = "_caudra/session/boundary";
        const AUTOPILOT_CONTROL: &str = "_caudra/autopilot/control";
        const WORKFLOW_FEATURE: &str = "workflow";
        const AUTOMATION_FEATURE: &str = "automation";
        const RUNTIME_FEATURES: &str =
            "a tab advertises what its runtime runs, and this one runs no workflows or automations";
        const RETRY_NOW: &str = "_caudra/session/retryNow";
        const STRUCTURED_EVENT: &str = "_caudra/event";
        const STRUCTURED_OUTPUT: &str = "caudra/structuredOutput";
        const ENGAGED_ONCE: &str = "a controller's engage must engage the tab's autopilot once";
        const STOPPED_TASK_RETRIED: &str =
            "a controller's retry of a task that is not running must be an error";
        const AFTER_BOUNDARY: &str = "do not show this before a reload";
        const REVIEW_WORKFLOW: &str = "review-changes";
        const WORKFLOW_BUDGET: u32 = 1;
        const WORKING_DIRECTORY: &str = "Working directory: ";
        const IMAGE_SIDE: u32 = 4;
        const PNG_MIME: &str = "image/png";
        const SIDE_CALL: &str = "side-call";
        const MISSING_TOOL: &str = "missing_tool";
        const STREAMED_INPUT: u64 = 40;
        const RETIRING_BILLED: &str =
            "the retiring session keeps what its side question spent before the switch";
        const REPLACEMENT_UNBILLED: &str =
            "the session that takes its place is billed nothing of the side question";
        const TAB_MODE: &str = "a hub's prompt to a tab runs in the tab's mode";
        const QUEUE_CHANGED: &str = "_caudra/queue/changed";
        const QUEUE_LIST: &str = "_caudra/queue/list";
        const PLAIN_TOLD: &str = "a plain client must hear of no queue change the tab made";
        const GUIDE_LANE: &str = "steer";

        enum Ending {
            Remove,
            Withdraw,
            Consume,
        }

        struct Client {
            input: BufReader<Async<UnixStream>>,
            output: Async<UnixStream>,
            frames: Vec<Value>,
        }

        impl Client {
            fn connect(host: &AcpHost) -> Self {
                let (client, server) = UnixStream::pair().unwrap();
                host.connect(
                    BufReader::new(Async::new(server.try_clone().unwrap()).unwrap()),
                    Async::new(server).unwrap(),
                    MAX_LINE,
                );
                Self {
                    input: BufReader::new(Async::new(client.try_clone().unwrap()).unwrap()),
                    output: Async::new(client).unwrap(),
                    frames: Vec::new(),
                }
            }

            async fn send(&mut self, message: Value) {
                let line = format!("{message}\n");
                self.output.write_all(line.as_bytes()).await.unwrap();
            }

            async fn next(&mut self) -> Value {
                let mut line = String::new();
                assert_ne!(self.input.read_line(&mut line).await.unwrap(), 0);
                let frame: Value = serde_json::from_str(&line).unwrap();
                self.frames.push(frame.clone());
                frame
            }

            async fn response(&mut self, id: u64) -> Value {
                loop {
                    let frame = self.next().await;
                    if frame["id"] == id {
                        return frame;
                    }
                }
            }

            /// Replies to concurrent requests come in no fixed order.
            async fn responses<const N: usize>(&mut self, ids: [u64; N]) -> [Value; N] {
                let mut found = ids.map(|_| None);
                while found.iter().any(Option::is_none) {
                    let frame = self.next().await;
                    if let Some(index) = ids.iter().position(|id| frame["id"] == *id) {
                        found[index] = Some(frame);
                    }
                }
                found.map(Option::unwrap)
            }

            async fn method(&mut self, method: &str) -> Value {
                loop {
                    let frame = self.next().await;
                    if frame["method"] == method {
                        return frame;
                    }
                }
            }

            async fn text(&mut self, text: &str) {
                while self.next().await["params"]["update"]["content"]["text"] != text {}
            }
        }

        #[track_caller]
        fn service<T>(
            runtime: &mut SessionRuntime,
            ctx: &SpawnCtx,
            work: impl Future<Output = T>,
        ) -> impl Future<Output = T> {
            let caller = Location::caller();
            async move {
                future::race(work, async {
                    future::race(
                        async {
                            loop {
                                let hold = ctx.restore_holds.received.recv_async().await.ok();
                                runtime.hear_restore_hold(hold, ctx);
                            }
                        },
                        async {
                            Timer::after(REPLY_DEADLINE).await;
                            panic!("{DEADLINE} at {caller}");
                        },
                    )
                    .await
                })
                .await
            }
        }

        /// What the fixture's runtime hears next.
        enum Next {
            Event(Box<Envelope>),
            RunFinished,
            PersonPrompted(Option<Controller>),
        }

        #[track_caller]
        fn drive<T>(
            runtime: &mut SessionRuntime,
            work: impl Future<Output = T>,
        ) -> impl Future<Output = T> {
            let caller = Location::caller();
            async move {
                future::race(work, async {
                    future::race(
                        async {
                            loop {
                                let next = future::race(
                                    async {
                                        Next::Event(Box::new(
                                            runtime.handles.agent_rx.recv_async().await.unwrap(),
                                        ))
                                    },
                                    future::race(
                                        async {
                                            let finished = runtime
                                                .handles
                                                .queue
                                                .sender()
                                                .run_finished()
                                                .recv_async();
                                            if finished.await.is_err() {
                                                future::pending::<()>().await;
                                            }
                                            Next::RunFinished
                                        },
                                        async {
                                            let prompted =
                                                runtime.handles.person_prompts.recv_async();
                                            match prompted.await {
                                                Ok(prompter) => Next::PersonPrompted(prompter),
                                                Err(_) => future::pending().await,
                                            }
                                        },
                                    ),
                                )
                                .await;
                                match next {
                                    Next::Event(event) => {
                                        let actions = runtime.handle_agent(event);
                                        assert!(actions.is_none_or(|actions| actions.is_empty()));
                                    }
                                    Next::PersonPrompted(prompter) => {
                                        runtime.app.hear_person_prompt(prompter.as_ref());
                                    }
                                    Next::RunFinished => {}
                                }
                                runtime.handles.allow_next_turn(runtime.next_turn_ready());
                            }
                        },
                        async {
                            Timer::after(REPLY_DEADLINE).await;
                            panic!("{DEADLINE} at {caller}");
                        },
                    )
                    .await
                })
                .await
            }
        }

        /// Handles the tab's events until it heard `text` stream, as the tab's loop does.
        async fn hear_text(runtime: &mut SessionRuntime, text: &str) {
            future::race(
                async {
                    loop {
                        let envelope = runtime.handles.agent_rx.recv_async().await.unwrap();
                        let heard = matches!(&envelope.event, AgentEvent::TextDelta { text: said } if said == text);
                        let actions = runtime.handle_agent(Box::new(envelope));
                        assert!(actions.is_none_or(|actions| actions.is_empty()));
                        if heard {
                            break;
                        }
                    }
                },
                async {
                    Timer::after(REPLY_DEADLINE).await;
                    panic!("{DEADLINE}");
                },
            )
            .await;
        }

        fn drain_native(runtime: &mut SessionRuntime) {
            while let Ok(event) = runtime.handles.agent_rx.try_recv() {
                let actions = runtime.handle_agent(Box::new(event));
                assert!(actions.is_none_or(|actions| actions.is_empty()));
            }
        }

        /// Answers the question `request_id` names as the tab's user does, once the answer
        /// landed, and checks the question was still open.
        async fn answer_in_tab(runtime: &mut SessionRuntime, request_id: &str) {
            let (answered, open) = flume::bounded(1);
            runtime
                .app
                .answer_question(request_id, PRIVATE_REPLY.into(), move |_, was_open| {
                    answered.send(was_open).unwrap();
                });
            runtime.app.land_answers().await;
            assert_eq!(open.try_recv(), Ok(true));
        }

        fn assert_answerer(value: &Value, native: bool) {
            let by: Answerer = serde_json::from_value(value.clone()).unwrap();
            if native {
                assert_eq!(by, Answerer::User);
            } else {
                assert!(
                    matches!(by, Answerer::Controller { label } if label.starts_with(CONTROLLER_PREFIX))
                );
            }
        }

        fn emit(runtime: &SessionRuntime, event: AgentEvent) {
            emit_under(runtime, runtime.app.run_id, event);
        }

        fn emit_under(runtime: &SessionRuntime, run_id: u64, event: AgentEvent) {
            runtime_events(&runtime.handles)
                .publish(Envelope {
                    event,
                    run_id,
                    subagent: None,
                    workflow: None,
                    task: None,
                })
                .unwrap();
        }

        /// Runs the tab's session in a slot of a host serving the TUI's tabs, as its embedded
        /// host does.
        fn host_for(runtime: &mut SessionRuntime, ctx: &mut SpawnCtx) -> Served {
            let served = Served::on(ctx);
            runtime.open_session(ctx).unwrap();
            served
        }

        /// Publishes the tab's session and connects a client that loads it.
        async fn attach(
            runtime: &mut SessionRuntime,
            ctx: &SpawnCtx,
            served: &Served,
        ) -> (Client, Value) {
            runtime.sync_link(Some(&served.linked));
            published(runtime).await;
            join(runtime, ctx, &served.host).await
        }

        /// Withdraws the tab's session and shuts its host down.
        async fn leave(runtime: &mut SessionRuntime, ctx: &SpawnCtx, served: Served) {
            runtime.withdraw_link();
            service(runtime, ctx, served.shut_down()).await;
        }

        /// Connects a client to `host` that loads the runtime's session,
        /// and returns it with the features the load offered.
        async fn join(
            runtime: &mut SessionRuntime,
            ctx: &SpawnCtx,
            host: &AcpHost,
        ) -> (Client, Value) {
            join_with(runtime, ctx, host, json!({})).await
        }

        async fn join_with(
            runtime: &mut SessionRuntime,
            ctx: &SpawnCtx,
            host: &AcpHost,
            capabilities: Value,
        ) -> (Client, Value) {
            let mut client = Client::connect(host);
            client.send(json!({"id": INITIALIZE, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": capabilities}})).await;
            assert!(
                service(runtime, ctx, client.response(INITIALIZE))
                    .await
                    .get("error")
                    .is_none()
            );
            client.send(json!({"id": LOAD, "method": "session/load", "params": {"sessionId": runtime.id(), "cwd": runtime.app.state.session.cwd, "mcpServers": []}})).await;
            let loaded = service(runtime, ctx, client.response(LOAD)).await;
            assert!(loaded.get("error").is_none(), "{loaded}");
            let features = loaded["result"]["_meta"]["caudra"]["features"].clone();
            (client, features)
        }

        fn scripted_runtime() -> (Box<SessionRuntime>, SpawnCtx, BtwScript) {
            let (runtime, ctx, script) = gated_runtime();
            (Box::new(runtime), ctx, script)
        }

        /// A tab holding the exchange its record stores, its provider holding each run until
        /// the script answers.
        fn scripted_exchange_runtime() -> (Box<SessionRuntime>, SpawnCtx, BtwScript) {
            let exchange = crate::history_items(&[
                Message::user(INPUT_TEXT.into()),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: HISTORY_REPLY.into(),
                    }],
                    ..Default::default()
                },
            ]);
            let (runtime, mut ctx) = stored_runtime_prepared(|app, _| {
                app.state.session_mut().replace_messages(exchange.clone());
            });
            let mut runtime = Box::new(runtime);
            let (provider, script) = gated_provider();
            runtime.handles.model_slot.store(Arc::new(ModelSlot {
                model: runtime.app.state.model.clone(),
                provider,
                home: None,
            }));
            runtime.app.state.mode = Mode::Build;
            runtime.app.state.applied_mode = Mode::Build;
            ctx.config.generate_titles = false;
            (runtime, ctx, script)
        }

        fn select_mode(runtime: &mut SessionRuntime, planning: bool) {
            let mode = if planning { Mode::Plan } else { Mode::Build };
            runtime.app.select_mode(mode);
            runtime.commit_selection();
            if !runtime.app.runtime_in_process {
                smol::block_on(runtime.app.land_answers());
            }
        }

        /// A hub's prompt to a tab runs in the mode the tab had selected when it published its
        /// session, or in the one it switched to since, and leaves the tab in it.
        #[test_case(true, None; "published_in_plan")]
        #[test_case(false, Some(true); "switched_to_plan")]
        #[test_case(true, Some(false); "switched_to_build")]
        fn a_hub_prompt_runs_in_the_tabs_mode(published: bool, switched: Option<bool>) {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                select_mode(&mut runtime, published);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                if let Some(planning) = switched {
                    select_mode(&mut runtime, planning);
                    runtime.sync_link(Some(&served.linked));
                }
                let selected = runtime.app.agent_mode();
                assert_eq!(
                    selected.is_planning(),
                    switched.unwrap_or(published),
                    "{TAB_MODE}"
                );

                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": REMOTE_PROMPT}]}})).await;
                drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                let answered = drive(&mut runtime, client.response(PROMPT)).await;
                let ran = AgentMode::clone(&runtime.handles.execution_mode.load());
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();

                assert_eq!(answered["result"]["stopReason"], END_TURN, "{answered}");
                assert_eq!(ran, selected, "{TAB_MODE}");
            }));
        }

        #[test_case(false; "initial_incarnation")]
        #[test_case(true; "replacement_incarnation")]
        fn native_and_remote_prompts_run_once_in_owner_order_through_a_scripted_provider(
            respawn: bool,
        ) {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                if respawn {
                    transition_and_reload(&mut runtime, &ctx, &mut client, restore()).await;
                }
                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": REMOTE_PROMPT}]}})).await;
                let first = drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                assert_eq!(
                    first
                        .messages
                        .iter()
                        .filter(|message| message.first_text_content() == Some(REMOTE_PROMPT))
                        .count(),
                    1
                );
                runtime
                    .control(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                client.send(json!({"id": SECOND_PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": SECOND_REMOTE}], "_meta": {"caudra": {"delivery": "queue"}}}})).await;
                client.send(json!({"id": LIST, "method": "_caudra/queue/list", "params": {"sessionId": runtime.id()}})).await;
                let listed = drive(&mut runtime, client.response(LIST)).await;
                queue_agrees(&runtime);
                let entries = runtime.app.queue.snapshot_entries();
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].summary, LOCAL_PROMPT);
                assert!(entries[0].controller.is_none());
                assert_eq!(entries[1].summary, SECOND_REMOTE);
                let controller = entries[1].controller.as_ref().unwrap();
                assert!(controller.label.starts_with(CONTROLLER_PREFIX));
                assert_eq!(
                    listed["result"]["items"][1]["controller"]["label"],
                    controller.label
                );
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                assert_eq!(
                    drive(&mut runtime, client.response(PROMPT)).await["result"]["stopReason"],
                    END_TURN
                );
                let second = drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                assert_eq!(
                    second.messages.last().unwrap().first_text_content(),
                    Some(LOCAL_PROMPT)
                );
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                let third = drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                assert_eq!(
                    third.messages.last().unwrap().first_text_content(),
                    Some(SECOND_REMOTE)
                );
                for prompt in [REMOTE_PROMPT, LOCAL_PROMPT, SECOND_REMOTE] {
                    assert_eq!(
                        third
                            .messages
                            .iter()
                            .filter(|message| message.first_text_content() == Some(prompt))
                            .count(),
                        1
                    );
                }
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                assert_eq!(
                    drive(&mut runtime, client.response(SECOND_PROMPT)).await["result"]["stopReason"],
                    END_TURN
                );
                for id in [PROMPT, SECOND_PROMPT] {
                    assert_eq!(
                        client
                            .frames
                            .iter()
                            .filter(|frame| frame["id"] == id)
                            .count(),
                        1
                    );
                }
                let echoes: Vec<_> = client
                    .frames
                    .iter()
                    .filter(|frame| {
                        frame["params"]["update"]["sessionUpdate"] == "user_message_chunk"
                            && frame["params"]["update"]["content"]["text"] == SECOND_REMOTE
                    })
                    .collect();
                assert_eq!(echoes.len(), 1);
                assert_eq!(
                    echoes[0]["params"]["_meta"]["caudra"]["controller"]["label"],
                    controller.label
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test_case(false, None; "remote_wins")]
        #[test_case(true, None; "native_wins")]
        #[test_case(false, Some(restore); "remote_wins_after_respawn")]
        #[test_case(true, Some(restore); "native_wins_after_respawn")]
        #[test_case(false, Some(profile); "remote_wins_after_a_profile_switch")]
        #[test_case(true, Some(profile); "native_wins_after_a_profile_switch")]
        #[test_case(false, Some(rebind); "remote_wins_after_a_rebind")]
        #[test_case(true, Some(rebind); "native_wins_after_a_rebind")]
        fn native_and_remote_question_answers_close_both_cards_once(
            native: bool,
            transition: Option<fn() -> Transition>,
        ) {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx, _receiver) = queue_runtime();
                let mut runtime = Box::new(runtime);
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                if let Some(transition) = transition {
                    let retired = runtime_answers(&runtime.handles);
                    transition_and_reload(&mut runtime, &ctx, &mut client, transition()).await;
                    assert!(Arc::ptr_eq(&retired, &runtime_answers(&runtime.handles)));
                }
                let answers = runtime_answers(&runtime.handles);
                let sender = runtime_events(&runtime.handles).sender(runtime.app.run_id);
                let pending = answers
                    .ask(
                        &sender,
                        QuestionEvent {
                            questions: vec![AskedQuestion {
                                question: QUESTION.into(),
                                ..Default::default()
                            }],
                            ..Default::default()
                        },
                    )
                    .await;
                let asked = drive(&mut runtime, client.method(QUESTION_METHOD)).await;
                runtime.follow_until(|app| app.question_form.is_open());
                drain_native(&mut runtime);
                assert!(runtime.app.question_form.is_open());
                assert_eq!(
                    asked["params"]["question"]["request_id"],
                    pending.request_id()
                );
                if native {
                    answer_in_tab(&mut runtime, pending.request_id()).await;
                }
                client.send(json!({"id": asked["id"], "result": {"reply": if native { LOSING_REPLY } else { PRIVATE_REPLY }}})).await;
                let resolved = drive(&mut runtime, client.method(QUESTION_RESOLVED)).await;
                runtime.follow_until(|app| !app.question_form.is_open());
                drain_native(&mut runtime);
                assert!(!runtime.app.question_form.is_open());
                assert!(!answers.answer(pending.request_id(), LOSING_REPLY.into()));
                assert_eq!(pending.try_recv().unwrap(), PRIVATE_REPLY);
                assert!(pending.try_recv().is_err());
                assert_eq!(resolved["params"]["requestId"], pending.request_id());
                assert_answerer(&resolved["params"]["by"], native);
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| (frame["method"] == REQUEST_RESOLVED
                            || frame["method"] == REQUEST_CANCELLED)
                            && frame["params"]["requestId"] == asked["id"])
                        .count(),
                    1
                );
                assert!(
                    client
                        .frames
                        .iter()
                        .all(|frame| !frame.to_string().contains(PRIVATE_REPLY))
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        /// A question pending as the session is asked onto another profile
        /// or directory keeps it where it is: the move is refused before a
        /// boundary opens, and the question stays answerable once from
        /// either card, the answer closing both.
        #[test_case(profile, PROFILE_BUSY, false; "profile_remote_wins")]
        #[test_case(profile, PROFILE_BUSY, true; "profile_native_wins")]
        #[test_case(rebind, CWD_BUSY_ERR, false; "rebind_remote_wins")]
        #[test_case(rebind, CWD_BUSY_ERR, true; "rebind_native_wins")]
        fn a_question_pending_through_a_transition_is_answered_once(
            transition: fn() -> Transition,
            refusal: &str,
            native: bool,
        ) {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx, _receiver) = queue_runtime();
                let mut runtime = Box::new(runtime);
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let answers = runtime_answers(&runtime.handles);
                let sender = runtime_events(&runtime.handles).sender(runtime.app.run_id);
                let pending = answers
                    .ask(
                        &sender,
                        QuestionEvent {
                            questions: vec![AskedQuestion {
                                question: QUESTION.into(),
                                ..Default::default()
                            }],
                            ..Default::default()
                        },
                    )
                    .await;
                let asked = drive(&mut runtime, client.method(QUESTION_METHOD)).await;
                runtime.follow_until(|app| app.question_form.is_open());
                drain_native(&mut runtime);
                assert!(runtime.app.question_form.is_open());

                let refused = runtime.own(
                    |reply| SessionCommand::Transition {
                        transition: transition(),
                        reply,
                    },
                    &ctx,
                );
                assert!(
                    matches!(&refused, Err(ControlError::Failed(message)) if message == refusal),
                    "{refused:?}"
                );
                drain_native(&mut runtime);
                assert!(runtime.app.question_form.is_open());
                if native {
                    answer_in_tab(&mut runtime, pending.request_id()).await;
                }
                client.send(json!({"id": asked["id"], "result": {"reply": if native { LOSING_REPLY } else { PRIVATE_REPLY }}})).await;
                let resolved = drive(&mut runtime, client.method(QUESTION_RESOLVED)).await;
                runtime.follow_until(|app| !app.question_form.is_open());
                drain_native(&mut runtime);

                assert!(!runtime.app.question_form.is_open());
                assert!(!answers.answer(pending.request_id(), LOSING_REPLY.into()));
                assert_eq!(pending.try_recv().unwrap(), PRIVATE_REPLY);
                assert!(pending.try_recv().is_err());
                assert_eq!(resolved["params"]["requestId"], pending.request_id());
                assert_answerer(&resolved["params"]["by"], native);
                assert!(
                    client
                        .frames
                        .iter()
                        .all(|frame| frame["method"] != BOUNDARY)
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test_case(false; "remote_wins")]
        #[test_case(true; "native_wins")]
        fn native_and_remote_permission_answers_close_both_cards_once(native: bool) {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx, _receiver) = queue_runtime();
                let mut runtime = Box::new(runtime);
                runtime
                    .app
                    .permissions
                    .set_session_mode(Some(PermissionMode::Ask));
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let permissions = runtime_permissions(&runtime.app);
                let checking = Arc::clone(&permissions);
                let answers = runtime_answers(&runtime.handles);
                let events = runtime_events(&runtime.handles).sender(runtime.app.run_id);
                let enforced = smol::spawn(async move {
                    checking
                        .enforce(
                            &ToolKey::native("bash"),
                            &PermissionScopes::single(PERMISSION_COMMAND.into()),
                            &json!({"command": PERMISSION_COMMAND}),
                            &events,
                            Some(&answers),
                            PERMISSION_ID,
                            &CancelToken::none(),
                            None,
                        )
                        .await
                        .is_ok()
                });
                let asked = drive(&mut runtime, client.method(PERMISSION_METHOD)).await;
                runtime.follow_until(|app| app.permission_prompt.is_open());
                drain_native(&mut runtime);
                assert!(runtime.app.permission_prompt.is_open());
                if native {
                    runtime.app.apply_permission_decision(PermissionDecision {
                        request_id: PERMISSION_ID.into(),
                        answer: PermissionAnswer::Deny,
                    });
                    runtime.app.finish_permission_jobs();
                }
                client.send(json!({"id": asked["id"], "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}})).await;
                let resolved = drive(&mut runtime, client.method(PERMISSION_RESOLVED)).await;
                runtime.follow_until(|app| !app.permission_prompt.is_open());
                drain_native(&mut runtime);
                assert!(!runtime.app.permission_prompt.is_open());
                assert!(!permissions.answer(PERMISSION_ID, PermissionAnswer::Deny));
                assert_eq!(drive(&mut runtime, enforced).await, !native);
                assert_eq!(resolved["params"]["requestId"], PERMISSION_ID);
                assert_answerer(&resolved["params"]["by"], native);
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| (frame["method"] == REQUEST_RESOLVED
                            || frame["method"] == REQUEST_CANCELLED)
                            && frame["params"]["requestId"] == asked["id"])
                        .count(),
                    1
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test_case(false; "remote_cancel")]
        #[test_case(true; "native_cancel")]
        fn cancelling_a_real_turn_from_either_side_cannot_cancel_the_next_run(native: bool) {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": REMOTE_PROMPT}]}})).await;
                drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                let run_id = runtime.app.run_id;
                client.send(json!({"id": CANCEL, "method": "_caudra/session/cancel", "params": {"sessionId": runtime.id(), "_meta": {"caudra": {"runId": run_id + 1}}}})).await;
                let refused = drive(&mut runtime, client.response(CANCEL)).await;
                assert_eq!(
                    refused["result"]["_meta"]["caudra"]["cancel"],
                    json!({"status": "notIssued"})
                );
                if native {
                    assert_eq!(
                        runtime
                            .control(
                                |reply| SessionCommand::CancelRun {
                                    target: CancelTarget::Run(run_id),
                                    reply
                                },
                                &ctx
                            )
                            .unwrap(),
                        CancelOutcome::Cancelled { run_id }
                    );
                } else {
                    client.send(json!({"method": "session/cancel", "params": {"sessionId": runtime.id(), "_meta": {"caudra": {"runId": run_id}}}})).await;
                }
                assert_eq!(
                    drive(&mut runtime, client.response(PROMPT)).await["result"]["stopReason"],
                    CANCELLED
                );
                drain_native(&mut runtime);
                client.send(json!({"id": SECOND_PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": SECOND_REMOTE}]}})).await;
                drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                let next_run = runtime.app.run_id;
                assert!(next_run > run_id);
                client.send(json!({"id": CANCEL, "method": "_caudra/session/cancel", "params": {"sessionId": runtime.id(), "_meta": {"caudra": {"runId": run_id}}}})).await;
                let stale = drive(&mut runtime, client.response(CANCEL)).await;
                assert_eq!(
                    stale["result"]["_meta"]["caudra"]["cancel"],
                    json!({"status": "stale", "currentRunId": next_run})
                );
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                assert_eq!(
                    drive(&mut runtime, client.response(SECOND_PROMPT)).await["result"]["stopReason"],
                    END_TURN
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test]
        fn queue_edits_from_either_side_refuse_the_other_sides_stale_revision() {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx) = idle_runtime_with_context();
                let mut runtime = Box::new(runtime);
                runtime.app.state.mode = Mode::Build;
                let served = host_for(&mut runtime, &mut ctx);
                runtime.handles.allow_next_turn(false);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": REMOTE_PROMPT}], "_meta": {"caudra": {"delivery": "queue"}}}})).await;
                client.send(json!({"id": LIST, "method": "_caudra/queue/list", "params": {"sessionId": runtime.id()}})).await;
                let listed = service(&mut runtime, &ctx, client.response(LIST)).await;
                let old_revision = listed["result"]["revision"].as_u64().unwrap();
                queue_agrees(&runtime);
                let original = runtime.app.queue.snapshot_entries().remove(0);
                let input = Box::new(runtime.app.build_agent_input(&queued_message(LOCAL_PROMPT)));
                assert!(
                    runtime
                        .control(
                            |reply| SessionCommand::Queue(QueueRequest::Edit {
                                id: original.id,
                                expected_revision: Some(old_revision),
                                input,
                                reply
                            }),
                            &ctx
                        )
                        .unwrap()
                );
                client.send(json!({"id": CONTROL, "method": "_caudra/queue/edit", "params": {"sessionId": runtime.id(), "id": original.id, "expectedRevision": old_revision, "prompt": [{"type": "text", "text": EDITED_PROMPT}]}})).await;
                let stale = service(&mut runtime, &ctx, client.response(CONTROL)).await;
                assert_eq!(stale["result"]["outcome"]["status"], "stale");
                assert_eq!(
                    stale["result"]["queue"]["items"][0]["summary"],
                    LOCAL_PROMPT
                );
                let revision = stale["result"]["queue"]["revision"].as_u64().unwrap();
                client.send(json!({"id": CONTROL, "method": "_caudra/queue/edit", "params": {"sessionId": runtime.id(), "id": original.id, "expectedRevision": revision, "prompt": [{"type": "text", "text": EDITED_PROMPT}]}})).await;
                let applied = service(&mut runtime, &ctx, client.response(CONTROL)).await;
                assert_eq!(applied["result"]["outcome"]["status"], "applied");
                let input = Box::new(runtime.app.build_agent_input(&queued_message(LOCAL_PROMPT)));
                assert!(
                    matches!(runtime.control(|reply| SessionCommand::Queue(QueueRequest::Edit { id: original.id, expected_revision: Some(revision), input, reply }), &ctx), Err(ControlError::StaleQueue { expected, .. }) if expected == revision)
                );
                let edited = runtime.app.queue.snapshot_entries().remove(0);
                assert_eq!(edited.summary, EDITED_PROMPT);
                assert_eq!(edited.message_id, original.message_id);
                assert_eq!(edited.controller, original.controller);
                client
                    .send(
                        json!({"method": "session/cancel", "params": {"sessionId": runtime.id()}}),
                    )
                    .await;
                assert_eq!(
                    service(&mut runtime, &ctx, client.response(PROMPT)).await["result"]["stopReason"],
                    CANCELLED
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test_case(false; "remote_cancel")]
        #[test_case(true; "native_cancel")]
        fn task_guidance_and_subagent_cancellation_share_the_native_runtime(native: bool) {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx) = idle_runtime_with_context();
                let mut runtime = Box::new(runtime);
                let served = host_for(&mut runtime, &mut ctx);
                runtime.handles.allow_next_turn(false);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let (queue, _guidance) = steering_queue();
                let cancels = runtime_subagent_cancels(&runtime.handles).unwrap();
                let (trigger, cancelled) = CancelToken::new();
                let slot = cancels.insert(LIVE_TASK.into(), trigger);
                runtime_events(&runtime.handles)
                    .publish(Envelope {
                        event: AgentEvent::TextDelta {
                            text: REMOTE_PROMPT.into(),
                        },
                        run_id: runtime.app.run_id,
                        subagent: Some(SubagentInfo {
                            parent_tool_use_id: LIVE_TASK.into(),
                            task_id: LIVE_TASK.into(),
                            name: LIVE_TASK.into(),
                            prompt: None,
                            model: None,
                            thinking: None,
                            fast: false,
                            steer_tx: Some(queue.clone()),
                            control: None,
                        }),
                        task: None,
                        workflow: None,
                    })
                    .unwrap();
                emit(
                    &runtime,
                    AgentEvent::TextDelta {
                        text: MARKER.into(),
                    },
                );
                drive(&mut runtime, client.text(MARKER)).await;
                drain_native(&mut runtime);
                runtime
                    .control(
                        |reply| SessionCommand::GuideTask {
                            task_id: LIVE_TASK.into(),
                            message: queued_message(LOCAL_PROMPT),
                            interrupt: false,
                            reply,
                        },
                        &ctx,
                    )
                    .unwrap();
                client.send(json!({"id": CONTROL, "method": "_caudra/task/guide", "params": {"sessionId": runtime.id(), "taskId": LIVE_TASK, "message": REMOTE_PROMPT}})).await;
                let guided = drive(&mut runtime, client.response(CONTROL)).await;
                assert_eq!(
                    guided["result"],
                    json!({"taskId": LIVE_TASK, "state": "running", "guidance": "queued"})
                );
                assert_eq!(
                    queue
                        .entries()
                        .iter()
                        .map(|entry| entry.text.as_str())
                        .collect::<Vec<_>>(),
                    [LOCAL_PROMPT, REMOTE_PROMPT]
                );
                if native {
                    runtime.cancel_task(LIVE_TASK.into());
                } else {
                    client.send(json!({"id": CANCEL, "method": "_caudra/subagent/cancel", "params": {"sessionId": runtime.id(), "subagentId": LIVE_TASK}})).await;
                    assert_eq!(
                        drive(&mut runtime, client.response(CANCEL)).await["result"]["outcome"],
                        "stopped"
                    );
                }
                drive(&mut runtime, cancelled.cancelled()).await;
                assert!(cancelled.is_cancelled());
                cancels.retire(&LIVE_TASK.into(), slot);
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test]
        fn a_native_history_boundary_stops_live_delivery_until_load_resynchronizes() {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx, _) = queue_runtime();
                let mut runtime = Box::new(runtime);
                runtime.app.status = Status::Idle;
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let before = runtime.handles.events.snapshot();
                let retired = Arc::clone(&runtime.handles.history);
                let history = crate::history_items(&[Message::user(LOCAL_PROMPT.into())]);
                runtime
                    .own(
                        |reply| SessionCommand::Transition {
                            transition: Transition::Restore {
                                history,
                                rewrite_generation: 0,
                                model: None,
                            },
                            reply,
                        },
                        &ctx,
                    )
                    .unwrap();
                let boundary = service(&mut runtime, &ctx, client.method(BOUNDARY)).await;
                assert!(boundary["params"]["sequence"].as_u64().unwrap() > before.sequence);
                assert!(boundary["params"]["runId"].as_u64().unwrap() > before.run_id);
                assert!(Arc::ptr_eq(&retired, &runtime.handles.history));
                emit_under(
                    &runtime,
                    runtime.app.run_id - 1,
                    AgentEvent::TextDelta {
                        text: AFTER_BOUNDARY.into(),
                    },
                );
                client.send(json!({"id": LOAD, "method": "session/load", "params": {"sessionId": runtime.id(), "cwd": runtime.app.state.session.cwd, "mcpServers": []}})).await;
                let loaded = service(&mut runtime, &ctx, client.response(LOAD)).await;
                assert!(loaded.get("error").is_none(), "{loaded}");
                emit(
                    &runtime,
                    AgentEvent::TextDelta {
                        text: MARKER.into(),
                    },
                );
                service(&mut runtime, &ctx, client.text(MARKER)).await;
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| frame["method"] == BOUNDARY)
                        .count(),
                    1
                );
                assert!(client.frames.iter().all(|frame| frame["params"]["update"]["content"]["text"] != AFTER_BOUNDARY));
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        /// A `/cd` of a published tab names where it works now in the one
        /// boundary each attached client gets, and the host lists the
        /// session there from then on.
        #[test]
        fn a_cd_of_a_published_tab_tells_every_attached_client_where_it_works() {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx, _) = queue_runtime();
                let mut runtime = Box::new(runtime);
                runtime.app.status = Status::Idle;
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let (mut other, _) = join(&mut runtime, &ctx, &served.host).await;
                let destination = tempfile::tempdir().unwrap();
                let moved = destination.path().canonicalize().unwrap();
                runtime
                    .own(
                        |reply| SessionCommand::Transition {
                            transition: Transition::Rebind(Box::new(
                                WorkspaceRebindTarget::Local {
                                    cwd: moved.clone(),
                                    permissions: PermissionsConfig::default(),
                                },
                            )),
                            reply,
                        },
                        &ctx,
                    )
                    .unwrap();
                let told = service(&mut runtime, &ctx, client.method(BOUNDARY)).await;
                let other_told = service(&mut runtime, &ctx, other.method(BOUNDARY)).await;
                let listed = service(&mut runtime, &ctx, served.host.sessions()).await;
                client.send(json!({"id": LOAD, "method": "session/load", "params": {"sessionId": runtime.id(), "cwd": moved, "mcpServers": []}})).await;
                let loaded = service(&mut runtime, &ctx, client.response(LOAD)).await;
                emit(
                    &runtime,
                    AgentEvent::TextDelta {
                        text: MARKER.into(),
                    },
                );
                service(&mut runtime, &ctx, client.text(MARKER)).await;

                for notice in [&told, &other_told] {
                    assert_eq!(notice["params"]["cwd"], json!(moved));
                }
                assert!(loaded.get("error").is_none(), "{loaded}");
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| frame["method"] == BOUNDARY)
                        .count(),
                    1
                );
                assert_eq!(
                    listed
                        .iter()
                        .find(|open| open.id == runtime.id())
                        .and_then(|open| open.cwd.clone()),
                    Some(moved)
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        async fn transition_and_reload(
            runtime: &mut SessionRuntime,
            ctx: &SpawnCtx,
            client: &mut Client,
            transition: Transition,
        ) -> TransitionReceipt {
            runtime.app.status = Status::Idle;
            let receipt = runtime
                .own(
                    |reply| SessionCommand::Transition { transition, reply },
                    ctx,
                )
                .unwrap();
            service(runtime, ctx, client.method(BOUNDARY)).await;
            client.send(json!({"id": LOAD, "method": "session/load", "params": {"sessionId": runtime.id(), "cwd": runtime.app.state.session.cwd, "mcpServers": []}})).await;
            let loaded = service(runtime, ctx, client.response(LOAD)).await;
            assert!(loaded.get("error").is_none(), "{loaded}");
            receipt
        }

        /// Applies `transition` and waits for the session to take up the boundary it opened.
        async fn taken_up(runtime: &mut SessionRuntime, ctx: &SpawnCtx, transition: Transition) {
            let watcher = runtime.handles.events.subscribe();
            let receipt = runtime
                .own(
                    |reply| SessionCommand::Transition { transition, reply },
                    ctx,
                )
                .unwrap();
            drive(runtime, async {
                while let Ok(event) = watcher.recv_event_async().await {
                    if let SessionEvent::Boundary(snapshot) = event
                        && snapshot.first_run_id == receipt.boundary_run_id
                    {
                        return;
                    }
                }
                panic!("{NO_BOUNDARY}");
            })
            .await;
        }

        /// Has the tab's session take up `ctx`'s config, as a config reload does.
        fn enable_workflows(runtime: &mut SessionRuntime, ctx: &mut SpawnCtx) {
            ctx.config.features = ctx.config.features.with(Feature::Workflows);
            let settings = Box::new(Settings {
                config: ctx.config.clone(),
                prompt_profiles: Arc::clone(&ctx.prompt_profiles),
                mcp: runtime.mcp.handle.clone(),
            });
            runtime
                .control(
                    |reply| SessionCommand::ReloadSettings { settings, reply },
                    ctx,
                )
                .unwrap();
        }

        fn restore() -> Transition {
            Transition::Restore {
                history: Vec::new(),
                rewrite_generation: 0,
                model: None,
            }
        }

        fn profile() -> Transition {
            Transition::Profile {
                name: OTHER_PROFILE.into(),
                profile: None,
            }
        }

        fn rebind() -> Transition {
            let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
            Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                cwd,
                permissions: PermissionsConfig::default(),
            }))
        }

        /// A hub client hears the boundary once and keeps the same publication: once it loads
        /// again, a prompt it sends runs once, numbered as the boundary's first run.
        #[test_case(restore; "restore")]
        #[test_case(profile; "profile")]
        #[test_case(rebind; "rebind")]
        fn a_publication_keeps_sending_across_a_transition(transition: fn() -> Transition) {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let receipt =
                    transition_and_reload(&mut runtime, &ctx, &mut client, transition()).await;
                let watcher = runtime.handles.events.subscribe_envelopes();
                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": REMOTE_PROMPT}]}})).await;
                let request = drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                assert_eq!(
                    drive(&mut runtime, client.response(PROMPT)).await["result"]["stopReason"],
                    END_TURN
                );
                let ended = loop {
                    let envelope = watcher.recv_async().await.unwrap();
                    if envelope.subagent.is_none()
                        && matches!(envelope.event, AgentEvent::Done { .. })
                    {
                        break envelope.run_id;
                    }
                };
                assert_eq!(ended, receipt.boundary_run_id);
                assert_eq!(
                    request
                        .messages
                        .iter()
                        .filter(|message| message.first_text_content() == Some(REMOTE_PROMPT))
                        .count(),
                    1
                );
                let boundaries: Vec<_> = client
                    .frames
                    .iter()
                    .filter(|frame| frame["method"] == BOUNDARY)
                    .collect();
                assert_eq!(boundaries.len(), 1);
                assert_eq!(
                    boundaries[0]["params"]["runId"].as_u64(),
                    Some(receipt.boundary_run_id)
                );
                assert!(script.requests.try_recv().is_err());
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        const CLAIMED_RUN_SPARED: &str =
            "an Esc stops the run the session claimed before the tab heard from it";

        /// The session claims the prompt queued behind the tab's run as that run ends, and the
        /// user presses Esc before the tab has read a single event of the claimed run. The tab
        /// lets the claim go as its event loop does, again once the run's end reaches the queue,
        /// which comes after the run's `Done`.
        #[test]
        fn an_esc_stops_the_run_the_session_claimed_before_the_tab_heard_from_it() {
            smol::block_on(Box::pin(async {
                let (mut runtime, ctx, script) = scripted_runtime();
                let watcher = runtime_events(&runtime.handles).subscribe_envelopes();
                runtime
                    .control(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                let prompted = runtime.app.run_id;
                drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                runtime
                    .control(|reply| queue_submit(EDITED_PROMPT, reply), &ctx)
                    .unwrap();
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                future::race(
                    async {
                        loop {
                            let envelope = runtime.handles.agent_rx.recv_async().await.unwrap();
                            let ended = envelope.run_id == prompted
                                && envelope.subagent.is_none()
                                && matches!(envelope.event, AgentEvent::Done { .. });
                            let _ = runtime.handle_agent(Box::new(envelope));
                            if ended {
                                break;
                            }
                        }
                        let finished = runtime.handles.queue.sender().run_finished().clone();
                        loop {
                            runtime.handles.allow_next_turn(runtime.next_turn_ready());
                            let claimed = future::or(
                                async { Some(script.requests.recv_async().await.unwrap()) },
                                async {
                                    finished.recv_async().await.unwrap();
                                    None
                                },
                            )
                            .await;
                            if let Some(request) = claimed {
                                break request;
                            }
                        }
                    },
                    async {
                        Timer::after(REPLY_DEADLINE).await;
                        panic!("{CLAIMED_RUN_SPARED}");
                    },
                )
                .await;
                let claimed = runtime_cancels(&runtime.handles).current();
                let heard = runtime.app.run_id;
                for action in runtime.app.handle_cancel() {
                    let Action::CancelAgent { run_id } = action else {
                        panic!("{CLAIMED_RUN_SPARED}");
                    };
                    runtime.cancel_run(run_id);
                }
                let ended = drive(&mut runtime, async {
                    loop {
                        let event = watcher.recv_sequenced_async().await.unwrap();
                        if Some(event.envelope.run_id) == claimed
                            && event.envelope.subagent.is_none()
                            && let AgentEvent::Done { reason, .. } = &event.envelope.event
                        {
                            break *reason;
                        }
                    }
                })
                .await;
                drain_native(&mut runtime);

                assert!(claimed.is_some_and(|claimed| claimed > prompted));
                assert_eq!(heard, prompted, "{CLAIMED_RUN_SPARED}");
                assert_eq!(ended, DoneReason::Cancelled, "{CLAIMED_RUN_SPARED}");
                assert_eq!(runtime.app.cancelling_run, None, "{CLAIMED_RUN_SPARED}");
                runtime.handles.cancel();
            }));
        }

        fn says(message: &Message, said: &str) -> bool {
            message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text { text } if text == said))
        }

        /// A hub client's prompt with an image, queued while the loop is held
        /// in a turn the provider has not answered, is still waiting when a
        /// rewind opens its boundary: it carries over with its image, runs
        /// once after the boundary, and gets one reply. The turn that ran is
        /// the one the boundary ends.
        #[test]
        fn a_hub_prompt_waiting_through_a_transition_runs_once_with_its_extras() {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let image = png_source(IMAGE_SIDE, IMAGE_SIDE);
                runtime
                    .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                let held = drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                assert!(
                    held.messages
                        .iter()
                        .any(|message| says(message, LOCAL_PROMPT))
                );
                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": REMOTE_PROMPT}, {"type": "image", "data": image.data().unwrap().as_ref(), "mimeType": PNG_MIME}], "_meta": {"caudra": {"delivery": "queue"}}}})).await;
                client.send(json!({"id": LIST, "method": "_caudra/queue/list", "params": {"sessionId": runtime.id()}})).await;
                drive(&mut runtime, client.response(LIST)).await;
                assert_eq!(runtime.app.queue.snapshot_entries().len(), 1);

                runtime.app.status = Status::Idle;
                let receipt = runtime
                    .own(
                        |reply| SessionCommand::Transition {
                            transition: restore(),
                            reply,
                        },
                        &ctx,
                    )
                    .unwrap();
                let request = drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                assert!(runtime.app.run_id >= receipt.boundary_run_id);
                script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                let replied = drive(&mut runtime, client.response(PROMPT)).await;

                assert_eq!(replied["result"]["stopReason"], END_TURN);
                let prompted: Vec<_> = request
                    .messages
                    .iter()
                    .filter(|message| says(message, REMOTE_PROMPT))
                    .collect();
                assert_eq!(prompted.len(), 1);
                assert!(prompted[0].content.iter().any(
                    |block| matches!(block, ContentBlock::Image { source } if *source == image)
                ));
                assert!(
                    request
                        .messages
                        .iter()
                        .all(|message| !says(message, LOCAL_PROMPT))
                );
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| frame["id"] == PROMPT)
                        .count(),
                    1
                );
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| frame["method"] == BOUNDARY)
                        .count(),
                    1
                );
                assert!(script.requests.try_recv().is_err());
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        /// What the retired session's loop still sends after the tab moved
        /// to another session reaches neither the tab nor the host pump of
        /// the session that took its place.
        #[test]
        fn a_late_envelope_of_the_retired_session_is_dropped_by_the_tab_and_the_host_pump() {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx, _) = queue_runtime();
                let mut runtime = Box::new(runtime);
                runtime.app.status = Status::Idle;
                let retired = (runtime.id(), runtime.app.run_id);
                let Some(Action::NewSession(lease)) = runtime
                    .replace_session(&ctx, App::prepare_session_reset, App::commit_session_reset)
                    .unwrap()
                    .pop()
                else {
                    panic!("{NO_REPLACEMENT}");
                };
                runtime.start_new_session(lease, &ctx);
                runtime.finish_step(&ctx).unwrap();
                assert_ne!(runtime.id(), retired.0);
                assert!(runtime.app.run_id > retired.1);
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                emit_under(
                    &runtime,
                    retired.1,
                    AgentEvent::TextDelta {
                        text: AFTER_BOUNDARY.into(),
                    },
                );
                drain_native(&mut runtime);
                assert!(runtime.app.main_chat().streaming_text_is_empty());
                emit(
                    &runtime,
                    AgentEvent::TextDelta {
                        text: MARKER.into(),
                    },
                );
                service(&mut runtime, &ctx, client.text(MARKER)).await;
                hear_text(&mut runtime, MARKER).await;
                drain_native(&mut runtime);
                assert!(!runtime.app.main_chat().streaming_text_is_empty());
                assert!(client.frames.iter().all(|frame| frame["params"]["update"]["content"]["text"] != AFTER_BOUNDARY));
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test]
        fn a_published_tab_lists_workflows_started_by_a_replacement_runtime() {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx) = idle_runtime_with_context();
                let _receiver = own_queue(&mut runtime);
                runtime.app.status = Status::Streaming;
                let mut runtime = Box::new(runtime);
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                assert!(runtime.handles.read_resources.load().workflow.is_none());
                enable_workflows(&mut runtime, &mut ctx);
                runtime
                    .app
                    .permissions
                    .set_session_mode(Some(PermissionMode::Yolo));
                transition_and_reload(&mut runtime, &ctx, &mut client, restore()).await;
                let workflow = runtime.handles.workflow_handle().unwrap();
                let started = workflow
                    .request(WorkflowRequest::Start(LaunchRequest {
                        name: REVIEW_WORKFLOW.into(),
                        args: json!({"scope": LOCAL_PROMPT}),
                        agent_budget: Some(WORKFLOW_BUDGET),
                    }))
                    .await
                    .unwrap();
                let WorkflowResponse::Started(started) = started else {
                    panic!("expected a workflow run")
                };
                client.send(json!({"id": LIST, "method": "_caudra/task/list", "params": {"sessionId": runtime.id()}})).await;
                let listed = service(&mut runtime, &ctx, client.response(LIST)).await;
                assert_eq!(listed["result"]["workflows"].as_array().unwrap().len(), 1);
                assert_eq!(
                    listed["result"]["workflows"][0]["run_id"],
                    json!(started.run_id)
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test]
        fn a_local_cd_restarts_workflows_where_the_session_now_is() {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                enable_workflows(&mut runtime, &mut ctx);
                runtime
                    .app
                    .permissions
                    .set_session_mode(Some(PermissionMode::Yolo));
                taken_up(&mut runtime, &ctx, restore()).await;
                assert!(runtime.handles.workflow_handle().is_some());
                let destination = tempfile::tempdir().unwrap();
                let cwd = destination.path().canonicalize().unwrap();
                let cd = Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: cwd.clone(),
                    permissions: PermissionsConfig::default(),
                }));
                taken_up(&mut runtime, &ctx, cd).await;
                let workflow = runtime.handles.workflow_handle().unwrap();
                let started = workflow
                    .request(WorkflowRequest::Start(LaunchRequest {
                        name: REVIEW_WORKFLOW.into(),
                        args: json!({"scope": LOCAL_PROMPT}),
                        agent_budget: Some(WORKFLOW_BUDGET),
                    }))
                    .await
                    .unwrap();
                assert!(matches!(started, WorkflowResponse::Started(_)));
                let request = drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                let working_directory = format!("{WORKING_DIRECTORY}{}", cwd.display());
                assert!(request.messages.iter().any(|message| {
                    message
                        .first_text_content()
                        .is_some_and(|text| text.contains(&working_directory))
                }));
                runtime.handles.close();
            }));
        }

        #[test]
        fn a_hub_aside_uses_the_replacement_apps_context() {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, _script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                transition_and_reload(&mut runtime, &ctx, &mut client, restore()).await;
                runtime.app.state.mode = Mode::Build;
                client.send(json!({"id": ASIDE, "method": "_caudra/btw/ask", "params": {"sessionId": runtime.id(), "question": REMOTE_PROMPT}})).await;
                let started = service(&mut runtime, &ctx, client.response(ASIDE)).await;
                assert!(started.get("error").is_none(), "{started}");
                drain_native(&mut runtime);
                assert!(runtime.app.btw.is_running());
                let run_id = started["result"]["runId"].as_u64().unwrap();
                runtime
                    .control(
                        |reply| SessionCommand::Aside(AsideRequest::Stop { run_id, reply }),
                        &ctx,
                    )
                    .unwrap();
                let ended = service(&mut runtime, &ctx, client.method("_caudra/btw/ended")).await;
                assert_eq!(ended["params"]["asideId"], run_id.to_string());
                assert_eq!(ended["params"]["outcome"], CANCELLED);
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        /// A controller's engage with a goal reaches the tab's runtime, which admits the goal and
        /// engages autopilot once, so the client hears one Engaged.
        #[test]
        fn an_acp_goal_engage_on_a_tab_is_announced_once() {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, _script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                runtime.sync_link(Some(&served.linked));
                published(&mut runtime).await;
                let (mut client, _) = join_with(
                    &mut runtime,
                    &ctx,
                    &served.host,
                    json!({"_meta": {STRUCTURED_OUTPUT: 1}}),
                )
                .await;

                client.send(json!({"id": CONTROL, "method": AUTOPILOT_CONTROL, "params": {"sessionId": runtime.id(), "request": {"action": "engage", "goal": GOAL_CONDITION}}})).await;
                let engaged = service(&mut runtime, &ctx, client.response(CONTROL)).await;
                emit(
                    &runtime,
                    AgentEvent::TextDelta {
                        text: MARKER.into(),
                    },
                );
                service(&mut runtime, &ctx, client.text(MARKER)).await;

                assert_eq!(engaged["result"]["engaged"], true, "{engaged}");
                assert!(!engaged["result"]["goal"].is_null(), "{engaged}");
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| frame["method"] == STRUCTURED_EVENT
                            && frame["params"]["event"]["type"] == "autopilot"
                            && frame["params"]["event"]["event"] == "engaged")
                        .count(),
                    1,
                    "{ENGAGED_ONCE}"
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        /// A controller's retry of a task that already stopped reaches the tab's runtime, which
        /// has no conversation of it to retry and answers an error.
        #[test]
        fn a_controller_retry_now_on_a_stopped_task_is_an_error() {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx) = idle_runtime_with_context();
                let mut runtime = Box::new(runtime);
                let served = host_for(&mut runtime, &mut ctx);
                let history = runtime_history(&runtime.app).unwrap();
                history.reserve(OTHER_TASK).unwrap().complete(Vec::new());
                runtime.handles.allow_next_turn(false);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;

                client.send(json!({"id": CONTROL, "method": RETRY_NOW, "params": {"sessionId": runtime.id(), "taskId": OTHER_TASK}})).await;
                let retried = service(&mut runtime, &ctx, client.response(CONTROL)).await;

                assert!(
                    retried.get("error").is_some(),
                    "{STOPPED_TASK_RETRIED}: {retried}"
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test]
        fn every_advertised_control_reaches_an_app_backed_owner() {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx, script) = gated_runtime();
                let mut runtime = Box::new(runtime);
                runtime
                    .handles
                    .events
                    .track_queue(runtime.handles.queue.sender().revision());
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, features) = attach(&mut runtime, &ctx, &served).await;
                let features = features.as_array().unwrap();
                assert!(features.contains(&json!("session/fork")));
                assert!(features.contains(&json!("promptRetry")));
                for absent in [WORKFLOW_FEATURE, AUTOMATION_FEATURE] {
                    assert!(
                        !features.contains(&json!(absent)),
                        "{RUNTIME_FEATURES}: {absent}"
                    );
                }
                let unsupported: Vec<_> = ControlCapabilities::all()
                    .iter()
                    .map(|capability| ControlError::Unsupported(capability.clone()).to_string())
                    .collect();
                for feature in features {
                    let (method, mut params) = match feature.as_str().unwrap() {
                        "queue/messageId" | "prompt/pdf" | "prompt/planChoice" | "promptRetry"
                        | "session/new/model" | "session/compact" | "btw/shared"
                        | "session/fork" | "session/observe" => continue,
                        "queue" | "queue/details" => ("_caudra/queue/list", json!({})),
                        "queue/place" => (
                            "_caudra/queue/place",
                            json!({"expectedRevision": runtime.handles.queue.sender().revision().get(), "id": 0, "before": null}),
                        ),
                        "queue/send" => (
                            "_caudra/queue/send",
                            json!({"expectedRevision": runtime.handles.queue.sender().revision().get(), "id": 0}),
                        ),
                        "queue/replace" => (
                            "_caudra/queue/admission",
                            json!({"expectedRevision": runtime.handles.queue.sender().revision().get(), "id": 0, "admission": "interrupt"}),
                        ),
                        "queue/content" => ("_caudra/queue/get", json!({"id": 0})),
                        "queue/lanes" => (
                            "_caudra/queue/delivery",
                            json!({"expectedRevision": runtime.handles.queue.sender().revision().get(), "delivery": "batch"}),
                        ),
                        "session/rewind" => (
                            "_caudra/session/rewind",
                            json!({"messageId": MessageId::generate()}),
                        ),
                        "session/retry" => ("_caudra/session/retry", json!({})),
                        "session/rename" => {
                            ("_caudra/session/rename", json!({"title": FEATURE_TITLE}))
                        }
                        "session/list/arrangement" => ("session/list", json!({})),
                        "models/favorite" => (
                            "_caudra/models/favorite",
                            json!({"modelId": runtime.app.state.model.spec(), "favorite": true}),
                        ),
                        "task/guide" => (
                            "_caudra/task/guide",
                            json!({"taskId": MARKER, "message": REMOTE_PROMPT}),
                        ),
                        "task/list" => ("_caudra/task/list", json!({})),
                        "task/background" => ("_caudra/task/background", json!({"taskId": MARKER})),
                        "btw" => ("_caudra/btw/ask", json!({"question": REMOTE_PROMPT})),
                        "btw/newThread" => (
                            "_caudra/btw/ask",
                            json!({"question": REMOTE_PROMPT, "newThread": true}),
                        ),
                        "btw/tasks" => (
                            "_caudra/btw/ask",
                            json!({"taskId": MARKER, "question": REMOTE_PROMPT}),
                        ),
                        "btw/clarify" => (
                            "_caudra/btw/ask",
                            json!({"question": REMOTE_PROMPT, "clarify": {"context": FEATURE_TITLE}}),
                        ),
                        "btw/catchUp" => (
                            "_caudra/btw/ask",
                            json!({"catchUp": {"focus": FEATURE_TITLE}}),
                        ),
                        "session/changes" => ("_caudra/session/changes", json!({})),
                        "diff" => (
                            "_caudra/diff",
                            json!({"path": FEATURE_TITLE, "before": MARKER, "after": REMOTE_PROMPT}),
                        ),
                        "mcp/resources" => ("_caudra/mcp/resources", json!({})),
                        "tokens/estimate" => (
                            "_caudra/tokens/estimate",
                            json!({"items": [[{"type": "text", "text": REMOTE_PROMPT}]]}),
                        ),
                        "goal" => (
                            "_caudra/goal/control",
                            json!({"request": {"action": "setContinuationLimit", "limit": 3}}),
                        ),
                        "autopilot" => (
                            "_caudra/autopilot/control",
                            json!({"request": {"action": "stop"}}),
                        ),
                        "session/revert" => (
                            "_caudra/session/revert",
                            json!({"itemId": ItemId::generate(), "mode": "files"}),
                        ),
                        "session/unrevert" => ("_caudra/session/unrevert", json!({})),
                        "session/liveSwitch" => {
                            ("_caudra/session/liveSwitch", json!({"thinking": "off"}))
                        }
                        "session/retryNow" => ("_caudra/session/retryNow", json!({})),
                        "session/cancel" => ("_caudra/session/cancel", json!({})),
                        "changeRequestCompose" => (
                            "_caudra/changeRequest/compose",
                            json!({"base": "..", "head": "..", "noun": FEATURE_TITLE}),
                        ),
                        feature => panic!("advertised control has no test: {feature}"),
                    };
                    params["sessionId"] = json!(runtime.id());
                    client
                        .send(json!({"id": CONTROL, "method": method, "params": params}))
                        .await;
                    let response = service(&mut runtime, &ctx, client.response(CONTROL)).await;
                    assert_ne!(
                        response["error"]["code"], MISSING_METHOD,
                        "{feature}: {response}"
                    );
                    assert!(
                        !unsupported
                            .iter()
                            .any(|error| response["error"]["message"] == *error),
                        "{feature}: {response}"
                    );
                }
                runtime.follow_until(|app| app.state.session.title == FEATURE_TITLE);
                assert!(features.contains(&json!("session/compact")));
                runtime
                    .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                while !serde_json::to_string(
                    &service(&mut runtime, &ctx, script.requests.recv_async())
                        .await
                        .unwrap()
                        .messages,
                )
                .unwrap()
                .contains(LOCAL_PROMPT)
                {}
                client.send(json!({"id": COMPACT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": "/compact"}]}})).await;
                client.send(json!({"id": LIST, "method": "_caudra/queue/list", "params": {"sessionId": runtime.id()}})).await;
                let listed = service(&mut runtime, &ctx, client.response(LIST)).await;
                assert_eq!(listed["result"]["items"][0]["lane"], "compact");
                client.send(json!({"id": CANCEL, "method": "_caudra/session/cancel", "params": {"sessionId": runtime.id()}})).await;
                let [cancelled, compact] =
                    service(&mut runtime, &ctx, client.responses([CANCEL, COMPACT])).await;
                assert!(cancelled.get("error").is_none());
                assert_eq!(compact["result"]["stopReason"], CANCELLED);
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test]
        fn native_fork_handoff_publishes_a_new_app_tab_without_reloading_the_parent() {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_exchange_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, features) = attach(&mut runtime, &ctx, &served).await;
                assert!(
                    features
                        .as_array()
                        .unwrap()
                        .contains(&json!("session/fork"))
                );
                runtime
                    .control(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                let items = runtime.app.state.session.messages().to_vec();
                let parent = runtime.id();
                client.send(json!({"id": FORK, "method": "session/fork", "params": {"sessionId": parent, "cwd": runtime.app.state.session.cwd, "mcpServers": []}})).await;
                let (response, mut child) = future::zip(
                    service(&mut runtime, &ctx, client.response(FORK)),
                    hub_tab_opened(&served, |open| {
                        let TabOpen::Fork(receipt) = open else {
                            panic!("{NOT_A_FORK}");
                        };
                        assert_eq!(receipt.session.messages(), &items[..2]);
                        assert_eq!(receipt.draft.as_ref().unwrap().text, LOCAL_PROMPT);
                        ctx.spawn_runtime(
                            SessionTab {
                                session: receipt.session,
                                lease: receipt.lease,
                                link_private: false,
                                cursor: None,
                                stopping: None,
                            },
                            Vec::new(),
                            LoadProgress::SILENT,
                        )
                        .unwrap()
                    }),
                )
                .await;
                assert!(response.get("error").is_none(), "{response}");
                assert_eq!(response["result"]["sessionId"], json!(child.id()));
                assert_ne!(child.id(), parent);
                assert_eq!(child.app.input_box.buffer.value(), LOCAL_PROMPT);
                assert_eq!(runtime.app.state.session.messages(), items);
                assert_eq!(
                    response["result"]["_meta"]["caudra"]["fork"]["draft"][0]["text"],
                    LOCAL_PROMPT
                );
                assert_eq!(
                    response["result"]["_meta"]["caudra"]["fork"]["loadRequired"],
                    true
                );
                assert_eq!(served.host.sessions().await.len(), 2);
                // A joined tab holds no publication of its own, so its host keeps serving the
                // session the tab withdraws (R-6EXC2).
                let joined = |tab: &SessionRuntime| tab.handles.host_privacy().is_some();
                let (parent_joined, child_joined) = (joined(&runtime), joined(&child));
                runtime.withdraw_link();
                let hosted = served_ids(&served.host).await;
                assert!(hosted.contains(&child.id()));
                assert_eq!(hosted.contains(&parent), parent_joined);
                assert_eq!(hosted.len(), 1 + usize::from(parent_joined));
                client.send(json!({"id": LOAD, "method": "session/load", "params": {"sessionId": child.id(), "cwd": child.app.state.session.cwd, "mcpServers": []}})).await;
                assert!(
                    service(&mut child, &ctx, client.response(LOAD))
                        .await
                        .get("error")
                        .is_none()
                );
                child.withdraw_link();
                let hosted = served_ids(&served.host).await;
                assert_eq!(hosted.contains(&parent), parent_joined);
                assert_eq!(hosted.contains(&child.id()), child_joined);
                assert_eq!(
                    hosted.len(),
                    usize::from(parent_joined) + usize::from(child_joined)
                );
                leave(&mut runtime, &ctx, served).await;
                child.handles.cancel();
                runtime.handles.cancel();
            }));
        }

        #[test]
        fn batch_delivery_is_revision_fenced_and_interrupt_prompts_use_the_native_lane() {
            smol::block_on(Box::pin(async {
                let (runtime, mut ctx) = idle_runtime_with_context();
                let mut runtime = Box::new(runtime);
                runtime.app.state.mode = Mode::Build;
                let served = host_for(&mut runtime, &mut ctx);
                runtime.handles.allow_next_turn(false);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let revision = queue_revision(&runtime);
                client.send(json!({"id": CONTROL, "method": "_caudra/queue/delivery", "params": {"sessionId": runtime.id(), "delivery": "batch", "expectedRevision": revision}})).await;
                let applied = service(&mut runtime, &ctx, client.response(CONTROL)).await;
                assert_eq!(applied["result"]["outcome"]["status"], "applied");
                assert_eq!(applied["result"]["queue"]["delivery"], "batch");
                assert!(queue_revision(&runtime) > revision);
                client.send(json!({"id": CONTROL, "method": "_caudra/queue/delivery", "params": {"sessionId": runtime.id(), "delivery": "separate", "expectedRevision": revision}})).await;
                let stale = service(&mut runtime, &ctx, client.response(CONTROL)).await;
                assert_eq!(stale["result"]["outcome"]["status"], "stale");
                assert_eq!(stale["result"]["queue"]["delivery"], "batch");
                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": runtime.id(), "prompt": [{"type": "text", "text": REMOTE_PROMPT}], "_meta": {"caudra": {"delivery": "interrupt"}}}})).await;
                client.send(json!({"id": LIST, "method": "_caudra/queue/list", "params": {"sessionId": runtime.id()}})).await;
                let listed = service(&mut runtime, &ctx, client.response(LIST)).await;
                assert_eq!(listed["result"]["items"][0]["lane"], "interrupt");
                client.send(json!({"id": CANCEL, "method": "_caudra/session/cancel", "params": {"sessionId": runtime.id()}})).await;
                assert!(
                    service(&mut runtime, &ctx, client.response(CANCEL))
                        .await
                        .get("error")
                        .is_none()
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test_case(false; "remote_stop")]
        #[test_case(true; "native_stop")]
        fn native_aside_completion_reaches_acp_without_blocking_stop(native: bool) {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, _script) = scripted_runtime();
                runtime.app.state.mode = Mode::Build;
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                client.send(json!({"id": ASIDE, "method": "_caudra/btw/ask", "params": {"sessionId": runtime.id(), "question": REMOTE_PROMPT}})).await;
                let started = service(&mut runtime, &ctx, client.response(ASIDE)).await;
                let run_id = started["result"]["runId"].as_u64().unwrap();
                drain_native(&mut runtime);
                runtime.follow_until(|app| app.btw.is_running());
                client.send(json!({"id": CONTROL, "method": "_caudra/btw/cancel", "params": {"sessionId": runtime.id(), "runId": run_id + 1}})).await;
                let stale = service(&mut runtime, &ctx, client.response(CONTROL)).await;
                assert_eq!(stale["result"]["cancelled"], false);
                assert!(runtime.app.btw.is_running());
                if native {
                    assert!(
                        runtime
                            .control(
                                |reply| SessionCommand::Aside(AsideRequest::Stop { run_id, reply }),
                                &ctx
                            )
                            .unwrap()
                    );
                } else {
                    client.send(json!({"id": CONTROL, "method": "_caudra/btw/cancel", "params": {"sessionId": runtime.id(), "runId": run_id}})).await;
                    assert_eq!(
                        service(&mut runtime, &ctx, client.response(CONTROL)).await["result"]["cancelled"],
                        true
                    );
                }
                service(&mut runtime, &ctx, async {
                    while !client
                        .frames
                        .iter()
                        .any(|frame| frame["method"] == "_caudra/btw/ended")
                    {
                        client.next().await;
                    }
                })
                .await;
                let ended = client
                    .frames
                    .iter()
                    .find(|frame| frame["method"] == "_caudra/btw/ended")
                    .unwrap();
                assert_eq!(ended["params"]["asideId"], run_id.to_string());
                assert_eq!(ended["params"]["outcome"], CANCELLED);
                drain_native(&mut runtime);
                runtime.follow_until(|app| !app.btw.is_running());
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        /// A side question asked before an in-place `/new` bills the session it was asked in
        /// for what its runtime published before the switch, answered or `streaming` still, and
        /// the session that takes its place nothing.
        #[test_case(false; "answered")]
        #[test_case(true; "streaming")]
        fn a_side_question_spends_only_on_the_session_it_was_asked_in(streaming: bool) {
            smol::block_on(Box::pin(async {
                let (mut runtime, ctx, script) = scripted_runtime();
                runtime.app.state.mode = Mode::Build;
                let published = runtime.handles.events.subscribe_envelopes();
                let retired = runtime.id();
                let first = if streaming {
                    StreamResponse {
                        message: Message {
                            role: Role::Assistant,
                            content: vec![ContentBlock::tool_use(
                                SIDE_CALL,
                                MISSING_TOOL,
                                json!({}),
                            )],
                            ..Message::default()
                        },
                        usage: TokenUsage {
                            input: STREAMED_INPUT,
                            ..TokenUsage::default()
                        },
                        stop_reason: Some(StopReason::ToolUse),
                        ..StreamResponse::default()
                    }
                } else {
                    btw_reply(SCRIPTED_REPLY)
                };
                let billed = first.usage.input;
                runtime.app.start_btw(REMOTE_PROMPT.into());
                script.responses.send(first).unwrap();
                service(&mut runtime, &ctx, async {
                    while !matches!(
                        *published.recv_sequenced_async().await.unwrap().envelope,
                        Envelope {
                            event: AgentEvent::ModelUsage {
                                purpose: LedgerPurpose::Btw,
                                ..
                            },
                            run_id: HOST_EVENT_RUN_ID,
                            ..
                        }
                    ) {}
                })
                .await;
                if streaming {
                    service(&mut runtime, &ctx, script.requests.recv_async())
                        .await
                        .unwrap();
                }
                let Some(Action::NewSession(lease)) = runtime
                    .replace_session(&ctx, App::prepare_session_reset, App::commit_session_reset)
                    .unwrap()
                    .pop()
                else {
                    panic!("{NO_REPLACEMENT}");
                };
                runtime.start_new_session(lease, &ctx);
                runtime.finish_step(&ctx).unwrap();
                drain_native(&mut runtime);

                let side = LedgerPurpose::Btw.storage_name();
                let old = crate::load_app_session(retired, &runtime.app.storage).unwrap();
                assert_eq!(
                    old.usage_by_purpose().get(side).map(|usage| usage.input),
                    Some(billed),
                    "{RETIRING_BILLED}"
                );
                assert_eq!(
                    runtime.app.state.session.usage_by_purpose().get(side),
                    None,
                    "{REPLACEMENT_UNBILLED}"
                );
                assert_eq!(
                    runtime.app.state.token_usage.input, 0,
                    "{REPLACEMENT_UNBILLED}"
                );
                runtime.handles.cancel();
            }));
        }

        /// A change a person makes to the queue in the tab reaches the structured clients
        /// attached to its session, as a change a client makes does, and no plain one, which
        /// took no part in it. Each `drive` gives up at its deadline.
        #[test]
        fn a_queue_change_made_in_the_tab_reaches_attached_clients() {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                runtime.sync_link(Some(&served.linked));
                published(&mut runtime).await;
                let (mut client, _) = join_with(
                    &mut runtime,
                    &ctx,
                    &served.host,
                    json!({"_meta": {STRUCTURED_OUTPUT: 1}}),
                )
                .await;
                let (mut plain, _) = join_with(&mut runtime, &ctx, &served.host, json!({})).await;
                runtime
                    .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                runtime
                    .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                queue_agrees(&runtime);
                let id = runtime.app.queue.snapshot_entries()[0].id;
                runtime.app.queue.select(id);
                let before = Some(queue_revision(&runtime));

                runtime.handle_native_input(Msg::Key(key(KeyCode::Char('g'))));

                queue_agrees(&runtime);
                let revision = Some(queue_revision(&runtime));
                assert_ne!(revision, before);
                let announced = drive(&mut runtime, async {
                    loop {
                        let frame = client.next().await;
                        if frame["method"] == QUEUE_CHANGED
                            && frame["params"]["revision"] == json!(revision)
                        {
                            return frame;
                        }
                    }
                })
                .await;
                plain.send(json!({"id": LIST, "method": QUEUE_LIST, "params": {"sessionId": runtime.id()}})).await;
                let listed = drive(&mut runtime, plain.response(LIST)).await;
                assert_eq!(announced["params"]["items"][0]["lane"], GUIDE_LANE);
                assert!(listed["result"]["revision"].as_u64() >= revision);
                assert!(
                    plain
                        .frames
                        .iter()
                        .all(|frame| frame["params"]["revision"] != json!(revision)),
                    "{PLAIN_TOLD}"
                );
                runtime.app.remove_main_queue_item(id);
                queue_agrees(&runtime);
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }

        #[test_case(Ending::Remove; "native_removal")]
        #[test_case(Ending::Withdraw; "controller_withdrawal")]
        #[test_case(Ending::Consume; "turn_consumption")]
        fn held_resend_resolves_the_acp_prompt_once_by_message_identity(ending: Ending) {
            smol::block_on(Box::pin(async {
                let (mut runtime, mut ctx, script) = scripted_runtime();
                let served = host_for(&mut runtime, &mut ctx);
                let (mut client, _) = attach(&mut runtime, &ctx, &served).await;
                let sid = runtime.id();
                runtime
                    .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap();
                drive(&mut runtime, script.requests.recv_async())
                    .await
                    .unwrap();
                let message_id = MessageId::generate();
                client.send(json!({"id": PROMPT, "method": "session/prompt", "params": {"sessionId": sid, "prompt": [{"type": "text", "text": REMOTE_PROMPT}], "_meta": {"caudra": {"messageId": message_id, "delivery": "queue"}}}})).await;
                client.send(json!({"id": LIST, "method": "_caudra/queue/list", "params": {"sessionId": sid}})).await;
                let listed = drive(&mut runtime, client.response(LIST)).await;
                assert_eq!(listed["result"]["items"][0]["messageId"], json!(message_id));
                queue_agrees(&runtime);
                let old_id = runtime.app.queue.snapshot_entries()[0].id;
                assert!(runtime.app.queue.hold_item(old_id));
                runtime.app.queue.select(old_id);
                runtime.handle_native_input(Msg::Key(key(KeyCode::Char('.'))));
                runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));
                queue_agrees(&runtime);
                let entries = runtime.app.queue.snapshot_entries();
                assert_eq!(entries.len(), 1);
                let resent = &entries[0];
                assert_ne!(resent.id, old_id);
                assert_eq!(resent.message_id, Some(message_id));
                let resent_id = resent.id;
                match ending {
                    Ending::Remove => {
                        runtime.app.queue.select(resent_id);
                        runtime.handle_native_input(Msg::Key(key(KeyCode::Delete)));
                    }
                    Ending::Withdraw => {
                        client.send(json!({"id": CANCEL, "method": "_caudra/session/cancel", "params": {"sessionId": sid}})).await;
                    }
                    Ending::Consume => {
                        script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                        let resent = drive(&mut runtime, script.requests.recv_async())
                            .await
                            .unwrap();
                        assert_eq!(
                            resent.messages.last().unwrap().first_text_content(),
                            Some(REMOTE_PROMPT)
                        );
                        script.responses.send(btw_reply(SCRIPTED_REPLY)).unwrap();
                    }
                }
                let response = if matches!(ending, Ending::Withdraw) {
                    let [response, cancelled] =
                        drive(&mut runtime, client.responses([PROMPT, CANCEL])).await;
                    assert!(cancelled.get("error").is_none());
                    response
                } else {
                    drive(&mut runtime, client.response(PROMPT)).await
                };
                assert_eq!(
                    response["result"]["stopReason"],
                    if matches!(ending, Ending::Consume) {
                        END_TURN
                    } else {
                        CANCELLED
                    }
                );
                queue_agrees(&runtime);
                assert!(runtime.app.queue.snapshot_entries().is_empty());
                emit(
                    &runtime,
                    AgentEvent::QueueItemRemoved {
                        id: resent_id,
                        message_id: Some(message_id),
                        failure: None,
                    },
                );
                emit(
                    &runtime,
                    AgentEvent::TextDelta {
                        text: MARKER.into(),
                    },
                );
                drive(&mut runtime, async {
                    while client.next().await["params"]["update"]["content"]["text"] != MARKER {}
                })
                .await;
                assert_eq!(
                    client
                        .frames
                        .iter()
                        .filter(|frame| frame["id"] == PROMPT)
                        .count(),
                    1
                );
                leave(&mut runtime, &ctx, served).await;
                runtime.handles.cancel();
            }));
        }
    }

    fn queue_submit(text: &str, reply: ControlReply<QueueAdmission>) -> SessionCommand {
        chosen_submit(text, PromptAdmission::Queue, None, reply)
    }

    fn chosen_submit(
        text: &str,
        admission: PromptAdmission,
        plan_choice: Option<PlanChoice>,
        reply: ControlReply<QueueAdmission>,
    ) -> SessionCommand {
        SessionCommand::Queue(QueueRequest::Submit {
            prompt: QueuePrompt::Draft(queued_message(text)),
            admission,
            controller: (text == REMOTE_PROMPT).then(|| Controller {
                id: ControllerId::generate(),
                label: EARLIER_TITLE.into(),
            }),
            plan_choice,
            reply,
        })
    }

    fn controller_entry(
        runtime: &mut SessionRuntime,
        controller: Option<Controller>,
        lane: &QueueLane,
    ) -> QueueItemId {
        let queue = runtime_queue(&runtime.handles);
        if *lane == QueueLane::Compact {
            return queue.sender().push(QueueItem::compact(runtime.app.run_id));
        }
        let input = runtime
            .app
            .build_agent_input(&queued_message(REMOTE_PROMPT));
        let id = queue.sender().push(QueueItem::Message {
            input: Box::new(input),
            run_id: runtime.app.run_id,
            text: REMOTE_PROMPT.into(),
            image_count: 0,
            admission: match lane {
                QueueLane::Steer => PromptAdmission::Steer,
                QueueLane::Interrupt => PromptAdmission::Interrupt,
                _ => PromptAdmission::Queue,
            },
            displayed: *lane == QueueLane::Submitted,
            prepared: true,
            controller,
        });
        if *lane == QueueLane::Held {
            queue_agrees(runtime);
            assert!(runtime.app.queue.hold_item(id));
        }
        id
    }

    #[test]
    fn queue_listing_includes_every_lane_and_hidden_pending_inputs() {
        let (mut runtime, ctx) = paused_runtime();
        let controller = Controller {
            id: ControllerId::generate(),
            label: EARLIER_TITLE.into(),
        };
        let lanes = [
            QueueLane::Submitted,
            QueueLane::Queue,
            QueueLane::Steer,
            QueueLane::Interrupt,
            QueueLane::Compact,
            QueueLane::Held,
        ];
        let ids: Vec<_> = lanes
            .iter()
            .map(|lane| controller_entry(&mut runtime, Some(controller.clone()), lane))
            .collect();
        queue_agrees(&runtime);
        let listing = runtime
            .control(
                |reply| SessionCommand::Queue(QueueRequest::List { reply }),
                &ctx,
            )
            .unwrap();
        assert_eq!(listing.revision, queue_revision(&runtime));
        assert_eq!(listing.entries.len(), lanes.len());
        for ((entry, lane), id) in listing.entries.iter().zip(lanes).zip(ids) {
            assert_eq!(entry.id, id);
            assert_eq!(entry.lane, lane);
            if lane == QueueLane::Compact {
                assert!(entry.controller.is_none());
            } else {
                assert_eq!(entry.controller.as_ref(), Some(&controller));
                assert_eq!(entry.summary, REMOTE_PROMPT);
            }
        }
        runtime.handles.cancel();
    }

    #[test_case(QueueLane::Submitted, false; "idle_unclaimed_immediate")]
    #[test_case(QueueLane::Queue, false; "idle_queued")]
    #[test_case(QueueLane::Steer, false; "idle_steered")]
    #[test_case(QueueLane::Interrupt, false; "idle_replacement")]
    #[test_case(QueueLane::Held, false; "idle_held")]
    #[test_case(QueueLane::Submitted, true; "running_unclaimed_immediate")]
    #[test_case(QueueLane::Queue, true; "running_queued")]
    #[test_case(QueueLane::Steer, true; "running_steered")]
    #[test_case(QueueLane::Interrupt, true; "running_replacement")]
    #[test_case(QueueLane::Held, true; "running_held")]
    fn withdrawal_uses_controller_identity_not_display_label(lane: QueueLane, running: bool) {
        let (mut runtime, ctx, _script) = if running {
            let (runtime, ctx, script) = running_runtime();
            (runtime, ctx, Some(script))
        } else {
            let (runtime, ctx) = paused_runtime();
            (runtime, ctx, None)
        };
        let owner = Controller {
            id: ControllerId::generate(),
            label: EARLIER_TITLE.into(),
        };
        let other = Controller {
            id: ControllerId::generate(),
            label: owner.label.clone(),
        };
        let owned = controller_entry(&mut runtime, Some(owner.clone()), &lane);
        let theirs = controller_entry(&mut runtime, Some(other), &lane);
        let native = controller_entry(&mut runtime, None, &lane);
        let compact = controller_entry(&mut runtime, None, &QueueLane::Compact);
        let revision = runtime.handles.queue.sender().revision().get();
        let withdrawn = runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::WithdrawController {
                        controller: owner.id,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap();
        assert_eq!(
            withdrawn
                .removed
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            [owned]
        );
        assert!(withdrawn.revision > revision);
        let remaining = runtime.app.queue.snapshot_entries();
        for retained in [theirs, native, compact] {
            assert!(remaining.iter().any(|entry| entry.id == retained));
        }
        assert!(!remaining.iter().any(|entry| entry.id == owned));
        let repeated = runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::WithdrawController {
                        controller: owner.id,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap();
        assert!(repeated.removed.is_empty());
        assert_eq!(repeated.revision, withdrawn.revision);
        assert_eq!(runtime.handles.queue.sender().is_processing(), running);
        assert!(runtime.app.cancelling_run.is_none());
        runtime.handles.cancel();
    }

    #[test_case(PromptAdmission::Queue; "queued")]
    #[test_case(PromptAdmission::Steer; "steered")]
    #[test_case(PromptAdmission::Interrupt; "replacement")]
    fn prepared_queue_submit_preserves_the_full_input(admission: PromptAdmission) {
        let (mut runtime, ctx) = paused_runtime();
        let mut input = runtime
            .app
            .build_agent_input(&queued_message(REMOTE_PROMPT));
        input.message_id = Some(MessageId::generate());
        input.documents.push(DocumentSource {
            url: DOCUMENT_NAME.into(),
            filename: Some(DOCUMENT_NAME.into()),
            page_count: 1,
            stored: None,
            data: Some(DOCUMENT_DATA.into()),
        });
        input.preamble.push(Message::user(INPUT_PREAMBLE.into()));
        input.prompt = Some(Box::new(McpPromptRef {
            qualified_name: MCP_PROMPT.into(),
            arguments: [(INPUT_TEXT.into(), REMOTE_PROMPT.into())].into(),
        }));
        input.thinking = ThinkingConfig::Adaptive;
        input.fast = true;
        let expected = input.clone();
        runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::Submit {
                        prompt: QueuePrompt::Prepared(Box::new(input)),
                        admission,
                        controller: Some(Controller {
                            id: ControllerId::generate(),
                            label: EARLIER_TITLE.into(),
                        }),
                        plan_choice: None,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap();
        let queued = queued_messages(&runtime);
        let [(_, input, controller)] = queued.as_slice() else {
            panic!("{EXPECTED_MESSAGE}");
        };
        assert_eq!(input.message, expected.message);
        assert_eq!(input.message_id, expected.message_id);
        assert_eq!(input.documents, expected.documents);
        assert_eq!(input.images, expected.images);
        assert_eq!(input.mentions, expected.mentions);
        assert_eq!(input.commits, expected.commits);
        assert_eq!(
            serde_json::to_value(&input.preamble).unwrap(),
            serde_json::to_value(&expected.preamble).unwrap()
        );
        assert_eq!(input.mode, expected.mode);
        assert_eq!(input.plan, expected.plan);
        assert_eq!(input.thinking, expected.thinking);
        assert_eq!(input.fast, expected.fast);
        assert_eq!(input.resume, expected.resume);
        let expected_prompt = expected.prompt.unwrap();
        let prompt = input.prompt.as_ref().unwrap();
        assert_eq!(prompt.qualified_name, expected_prompt.qualified_name);
        assert_eq!(prompt.arguments, expected_prompt.arguments);
        assert_eq!(controller.as_ref().unwrap().label, EARLIER_TITLE);
        runtime.handles.cancel();
    }

    #[test_case(false; "accepted")]
    #[test_case(true; "stale")]
    fn one_shot_prepared_queue_edit_preserves_admission_and_replaces_all_content(stale: bool) {
        let (mut runtime, ctx) = held_runtime();
        let mut original = runtime
            .app
            .build_agent_input(&queued_message(REMOTE_PROMPT));
        original.message_id = Some(MessageId::generate());
        original.fast = true;
        let identity = original.clone();
        let controller = Controller {
            id: ControllerId::generate(),
            label: EARLIER_TITLE.into(),
        };
        let QueueOutcome::Queued(item) = runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::Submit {
                        prompt: QueuePrompt::Prepared(Box::new(original)),
                        admission: PromptAdmission::Queue,
                        controller: Some(controller.clone()),
                        plan_choice: None,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        queue_agrees(&runtime);
        let revision = queue_revision(&runtime);
        if stale {
            assert!(runtime.app.queue.begin_edit(item.id).is_some());
            assert!(
                runtime
                    .app
                    .queue
                    .finish_edit(item.id, queued_message(LOCAL_PROMPT))
            );
            queue_agrees(&runtime);
        }
        let before = queue_revision(&runtime);
        let mut replacement = identity.clone();
        replacement.message = EDITED_PROMPT.into();
        replacement.message_id = Some(MessageId::generate());
        replacement.mode = AgentMode::Build;
        replacement.fast = false;
        replacement.resume = !identity.resume;
        replacement.documents.push(DocumentSource {
            url: DOCUMENT_NAME.into(),
            filename: Some(DOCUMENT_NAME.into()),
            page_count: 1,
            stored: None,
            data: Some(DOCUMENT_DATA.into()),
        });
        replacement
            .preamble
            .push(Message::user(INPUT_PREAMBLE.into()));
        replacement.prompt = Some(Box::new(McpPromptRef {
            qualified_name: MCP_PROMPT.into(),
            arguments: [(INPUT_TEXT.into(), REMOTE_PROMPT.into())].into(),
        }));
        let expected = replacement.clone();
        let result = runtime.control(
            |reply| {
                SessionCommand::Queue(QueueRequest::Edit {
                    id: item.id,
                    expected_revision: Some(revision),
                    input: Box::new(replacement),
                    reply,
                })
            },
            &ctx,
        );
        if stale {
            assert!(
                matches!(result, Err(ControlError::StaleQueue { expected, actual }) if expected == revision && actual == before)
            );
            assert_eq!(queue_revision(&runtime), before);
        } else {
            assert!(matches!(result, Ok(true)));
            assert!(queue_revision(&runtime) > revision);
        }
        let queued = queued_messages(&runtime);
        let [(id, input, returned)] = queued.as_slice() else {
            panic!("{EXPECTED_MESSAGE}");
        };
        assert_eq!(*id, item.id);
        assert_eq!(returned.as_ref(), Some(&controller));
        assert_eq!(input.message_id, identity.message_id);
        assert_eq!(input.mode, identity.mode);
        assert_eq!(input.plan, identity.plan);
        assert_eq!(input.fast, identity.fast);
        assert_eq!(input.resume, identity.resume);
        assert_eq!(input.thinking, identity.thinking);
        if stale {
            assert_eq!(input.message, LOCAL_PROMPT);
            assert_eq!(input.documents, identity.documents);
        } else {
            assert_eq!(input.message, expected.message);
            assert_eq!(input.documents, expected.documents);
            assert_eq!(
                serde_json::to_value(&input.preamble).unwrap(),
                serde_json::to_value(&expected.preamble).unwrap()
            );
            assert_eq!(input.prompt.as_ref().unwrap().qualified_name, MCP_PROMPT);
        }
        runtime.handles.cancel();
    }

    enum EditingMutation {
        Edit,
        Move,
        Remove,
    }

    #[test_case(false, EditingMutation::Edit; "shared_edit")]
    #[test_case(false, EditingMutation::Move; "shared_move")]
    #[test_case(false, EditingMutation::Remove; "shared_remove")]
    #[test_case(true, EditingMutation::Edit; "held_edit")]
    #[test_case(true, EditingMutation::Move; "held_move")]
    #[test_case(true, EditingMutation::Remove; "held_remove")]
    fn remote_queue_mutations_do_not_take_an_open_native_edit(
        held: bool,
        mutation: EditingMutation,
    ) {
        let (mut runtime, ctx) = held_runtime();
        let QueueOutcome::Queued(item) = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        queue_agrees(&runtime);
        if held {
            assert!(runtime.app.queue.hold_item(item.id));
        }
        queue_agrees(&runtime);
        let before_edit = queue_revision(&runtime);
        runtime.app.queue.select(item.id);
        runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));
        queue_agrees(&runtime);
        let revision = queue_revision(&runtime);
        assert!(revision > before_edit);
        assert!(runtime.app.queue.snapshot_entries()[0].editing);
        let input = runtime
            .app
            .build_agent_input(&queued_message(EDITED_PROMPT));
        let result = match mutation {
            EditingMutation::Edit => runtime
                .control(
                    |reply| {
                        SessionCommand::Queue(QueueRequest::Edit {
                            id: item.id,
                            expected_revision: Some(revision),
                            input: Box::new(input),
                            reply,
                        })
                    },
                    &ctx,
                )
                .map(|_| ()),
            EditingMutation::Move => runtime
                .control(
                    |reply| {
                        SessionCommand::Queue(QueueRequest::Move {
                            id: item.id,
                            expected_revision: Some(revision),
                            up: true,
                            reply,
                        })
                    },
                    &ctx,
                )
                .map(|_| ()),
            EditingMutation::Remove => runtime
                .control(
                    |reply| {
                        SessionCommand::Queue(QueueRequest::Remove {
                            id: item.id,
                            expected_revision: Some(revision),
                            reply,
                        })
                    },
                    &ctx,
                )
                .map(|_| ()),
        };
        assert!(matches!(result, Err(ControlError::QueueEditing { id }) if id == item.id));
        assert_eq!(queue_revision(&runtime), revision);
        assert_eq!(
            runtime
                .app
                .queue
                .snapshot_entries()
                .iter()
                .map(|entry| (entry.id, entry.editing))
                .collect::<Vec<_>>(),
            [(item.id, true)]
        );
        runtime.app.input_box.set_input(LOCAL_PROMPT.into());
        runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));
        queue_agrees(&runtime);
        let listing = runtime.app.queue.snapshot_entries();
        assert_eq!(listing.len(), 1);
        assert_eq!(listing[0].summary, LOCAL_PROMPT);
        assert!(!listing[0].editing);
        if !held {
            let queued = queued_messages(&runtime);
            assert!(matches!(queued.as_slice(), [(_, input, _)] if input.message == LOCAL_PROMPT));
        }
        runtime.handles.cancel();
    }

    #[test_case(false; "edited_elsewhere")]
    #[test_case(true; "already_claimed")]
    fn queue_edits_refuse_a_stale_revision_without_mutating_the_queue(claimed: bool) {
        let (mut runtime, ctx, script) = gated_runtime();
        runtime.handles.allow_next_turn(false);
        let events = runtime_events(&runtime.handles);
        let QueueOutcome::Queued(item) = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        let expected = events.snapshot().queue_revision.unwrap();
        if claimed {
            runtime.handles.allow_next_turn(true);
            script
                .requests
                .recv_timeout(REPLY_DEADLINE)
                .expect(NO_RUN_STARTED);
        } else {
            queue_agrees(&runtime);
            assert!(runtime.app.queue.begin_edit(item.id).is_some());
            assert!(
                runtime
                    .app
                    .queue
                    .finish_edit(item.id, queued_message(LOCAL_PROMPT))
            );
            queue_agrees(&runtime);
        }
        let actual = events.snapshot().queue_revision.unwrap();
        let result = runtime.control(
            |reply| {
                SessionCommand::Queue(QueueRequest::FinishEdit {
                    id: item.id,
                    expected_revision: Some(expected),
                    message: queued_message(EDITED_PROMPT),
                    reply,
                })
            },
            &ctx,
        );
        assert!(
            matches!(result, Err(ControlError::StaleQueue { expected: stale, actual: current }) if stale == expected && current == actual)
        );
        assert_eq!(events.snapshot().queue_revision, Some(actual));
        queue_agrees(&runtime);
        assert_eq!(
            runtime
                .app
                .queue
                .pending_prompts()
                .iter()
                .map(|prompt| prompt.text.as_str())
                .collect::<Vec<_>>(),
            if claimed {
                Vec::new()
            } else {
                vec![LOCAL_PROMPT]
            }
        );
        runtime.handles.cancel();
    }

    #[test]
    fn competing_queue_edits_are_first_wins() {
        let (mut runtime, ctx) = paused_runtime();
        let QueueOutcome::Queued(item) = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        queue_agrees(&runtime);
        assert!(runtime.app.queue.begin_edit(item.id).is_some());
        queue_agrees(&runtime);
        let expected = queue_revision(&runtime);
        let controller = runtime.handles.runtime_control();
        let (first, first_reply) = ControlReply::channel();
        let (second, second_reply) = ControlReply::channel();
        for (message, reply) in [(LOCAL_PROMPT, first), (EDITED_PROMPT, second)] {
            controller
                .request(
                    SessionCommand::Queue(QueueRequest::FinishEdit {
                        id: item.id,
                        expected_revision: Some(expected),
                        message: queued_message(message),
                        reply,
                    })
                    .into(),
                )
                .unwrap();
        }
        let second = runtime.follow_until_answered(&second_reply, &ctx);
        assert!(matches!(first_reply.try_recv().unwrap(), Ok(true)));
        assert!(matches!(
            second,
            Err(ControlError::StaleQueue {
                expected: stale,
                actual
            }) if stale == expected && actual == queue_revision(&runtime)
        ));
        runtime.follow_until(|app| app.queue.pending_prompts()[0].text == LOCAL_PROMPT);
        runtime.handles.cancel();
    }

    #[test_case(false; "kept_row_keeps_its_extras")]
    #[test_case(true; "removed_row_is_not_resurrected")]
    fn a_transition_keeps_prepared_extras_without_reintroducing_removed_rows(removed: bool) {
        let (mut runtime, ctx) = held_runtime();
        let mut input = runtime
            .app
            .build_agent_input(&queued_message(REMOTE_PROMPT));
        input.documents.push(DocumentSource {
            url: DOCUMENT_NAME.into(),
            filename: Some(DOCUMENT_NAME.into()),
            page_count: 1,
            stored: None,
            data: Some(DOCUMENT_DATA.into()),
        });
        let QueueOutcome::Queued(receipt) = runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::Submit {
                        prompt: QueuePrompt::Prepared(Box::new(input)),
                        admission: PromptAdmission::Queue,
                        controller: Some(Controller {
                            id: ControllerId::generate(),
                            label: EARLIER_TITLE.into(),
                        }),
                        plan_choice: None,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        if removed {
            assert!(runtime.app.remove_main_queue_item(receipt.id).is_some());
        }
        runtime.app.checkpoint();
        let notices = |runtime: &mut SessionRuntime| {
            let chat = runtime.app.main_chat();
            (0..chat.message_count())
                .filter_map(|index| chat.message_at(index))
                .filter(|message| message.role == DisplayRole::Notice)
                .count()
        };
        let notices_before = notices(&mut runtime);
        runtime
            .own(
                |reply| SessionCommand::Transition {
                    transition: Transition::Restore {
                        history: Vec::new(),
                        rewrite_generation: 0,
                        model: None,
                    },
                    reply,
                },
                &ctx,
            )
            .unwrap();
        assert_eq!(
            runtime.app.queue.pending_prompts().len(),
            usize::from(!removed)
        );
        let documents = runtime
            .handles
            .queue
            .sender()
            .entries(|_, item, _| match item {
                QueueItem::Message { input, .. } => input.documents.len(),
                QueueItem::Compact { .. } => 0,
            });
        assert_eq!(documents, vec![1; usize::from(!removed)]);
        assert_eq!(notices(&mut runtime), notices_before);
        runtime.handles.cancel();
    }

    #[test_case(false; "native_bridge")]
    #[test_case(true; "keyboard")]
    fn pending_external_prompt_is_admitted_before_native_submission(keyboard: bool) {
        let (mut runtime, ctx) = held_runtime();
        runtime.app.status = Status::Streaming;
        runtime.app.update(Msg::Paste(LOCAL_PROMPT.into()));
        let (reply, remote) = ControlReply::channel();
        runtime
            .handles
            .runtime_control()
            .request(queue_submit(REMOTE_PROMPT, reply).into())
            .unwrap();

        let local = if keyboard {
            assert!(
                runtime
                    .handle_native_input(Msg::Key(key(KeyCode::Enter)))
                    .is_empty()
            );
            None
        } else {
            Some(
                runtime
                    .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
                    .unwrap(),
            )
        };

        let entries = runtime.app.queue.panel_entries();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.text.as_ref())
                .collect::<Vec<_>>(),
            [REMOTE_PROMPT, LOCAL_PROMPT]
        );
        assert_eq!(
            remote.try_recv().unwrap().unwrap().outcome,
            QueueOutcome::Queued(QueueReceipt {
                id: entries[0].id,
                position: 1
            })
        );
        if let Some(local) = local {
            assert_eq!(
                local.outcome,
                QueueOutcome::Queued(QueueReceipt {
                    id: entries[1].id,
                    position: 2
                })
            );
        }
        let prompts = runtime.app.queue.pending_prompts();
        assert_eq!(
            prompts[0]
                .controller
                .as_ref()
                .map(|controller| controller.label.as_str()),
            Some(EARLIER_TITLE)
        );
        assert_eq!(prompts[1].controller, None);
        runtime.handles.cancel();
    }

    #[test]
    fn keyboard_without_external_requests_keeps_immediate_admission() {
        let (mut runtime, _, _receiver) = queue_runtime();
        runtime.app.status = Status::Idle;
        runtime.app.update(Msg::Paste(LOCAL_PROMPT.into()));
        let run_id = runtime.app.run_id;

        let actions = runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));

        assert!(
            matches!(actions.as_slice(), [Action::SendMessage(input)] if input.message == LOCAL_PROMPT)
        );
        assert_eq!(runtime.app.run_id, run_id + 1);
        assert_eq!(runtime.app.status, Status::Streaming);
        assert!(runtime.app.queue.is_empty());
        runtime.handles.cancel();
    }

    #[test]
    fn queue_controls_edit_move_hold_and_remove_with_attribution() {
        let (mut runtime, ctx) = held_runtime();
        let QueueOutcome::Queued(remote) = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        let QueueOutcome::Queued(local) = runtime
            .control(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };

        assert!(
            runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::Move {
                        id: local.id,
                        expected_revision: None,
                        up: true,
                        reply
                    }),
                    &ctx
                )
                .unwrap()
        );
        assert_eq!(runtime.app.queue.panel_entries()[0].id, local.id);
        let draft = runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::BeginEdit {
                        id: remote.id,
                        expected_revision: None,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap()
            .unwrap();
        assert_eq!(draft.text, REMOTE_PROMPT);
        assert!(
            runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::FinishEdit {
                        id: remote.id,
                        expected_revision: None,
                        message: queued_message(EDITED_PROMPT),
                        reply
                    }),
                    &ctx
                )
                .unwrap()
        );
        assert!(
            runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::Hold {
                        id: remote.id,
                        expected_revision: None,
                        reply
                    }),
                    &ctx
                )
                .unwrap()
        );
        let held = runtime.app.queue.held_prompts().collect::<Vec<_>>();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].text, EDITED_PROMPT);
        assert_eq!(
            held[0]
                .controller
                .as_ref()
                .map(|controller| controller.label.as_str()),
            Some(EARLIER_TITLE)
        );
        assert!(
            runtime
                .app
                .queue
                .panel_entries()
                .iter()
                .any(|entry| entry.id == remote.id && entry.held)
        );
        assert!(
            runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::CancelEdit {
                        id: remote.id,
                        expected_revision: None,
                        reply
                    }),
                    &ctx
                )
                .unwrap()
        );
        assert!(
            runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::Remove {
                        id: remote.id,
                        expected_revision: None,
                        reply
                    }),
                    &ctx
                )
                .unwrap()
                .is_some()
        );
        assert!(
            !runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::Remove {
                        id: remote.id,
                        expected_revision: None,
                        reply
                    }),
                    &ctx
                )
                .unwrap()
                .is_some()
        );
        assert!(runtime.app.queue.held_prompts().next().is_none());
        assert_eq!(runtime.app.queue.panel_entries()[0].id, local.id);
        runtime.handles.cancel();
    }

    #[test]
    fn queue_refusal_does_not_admit_or_advance_the_run() {
        let (mut runtime, ctx, receiver) = queue_runtime();
        runtime.app.queue.disconnect();
        let run_id = runtime.app.run_id;

        assert_eq!(
            runtime
                .own(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
                .unwrap()
                .outcome,
            QueueOutcome::Refused(QueueRefusal::Closed)
        );
        assert_eq!(runtime.app.run_id, run_id);
        assert!(receiver.claim_idle(generation(&runtime)).is_empty());
        assert!(runtime.app.queue.is_empty());
        runtime.handles.cancel();
    }

    fn pause_queue(runtime: &mut SessionRuntime, paused: bool, ctx: &SpawnCtx) {
        runtime
            .control(
                |reply| SessionCommand::Queue(QueueRequest::Pause { paused, reply }),
                ctx,
            )
            .unwrap();
    }

    /// A controller's prompt waits behind a held queue, where the composer's is refused, even
    /// when the session is idle, and runs once the hold lifts.
    #[test]
    fn a_controller_prompt_waits_behind_a_held_queue() {
        let (mut runtime, ctx, script) = gated_runtime();
        runtime.app.status = Status::Idle;
        pause_queue(&mut runtime, true, &ctx);

        let outcome = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome;

        assert!(matches!(outcome, QueueOutcome::Queued(_)), "{outcome:?}");
        assert_eq!(runtime.app.status, Status::Idle);
        assert_eq!(runtime_queue(&runtime.handles).sender().len(), 1);
        pause_queue(&mut runtime, false, &ctx);
        script
            .requests
            .recv_timeout(REPLY_DEADLINE)
            .expect(NO_RUN_STARTED);
        runtime.handles.cancel();
    }

    /// A controller's prompt queues while a person chooses how a plan submission runs, and the
    /// session's next turn waits for the choice.
    #[test]
    fn a_controller_prompt_waits_behind_an_open_plan_choice() {
        let (mut runtime, ctx) = held_runtime();
        runtime.app.status = Status::Streaming;
        runtime
            .app
            .execution_mode
            .as_ref()
            .unwrap()
            .store(Arc::new(AgentMode::Build));
        runtime.app.enter_plan();
        runtime.app.input_box.set_input(LOCAL_PROMPT.into());
        runtime.handle_native_input(Msg::Key(key(KeyCode::Enter)));
        assert!(runtime.app.plan_choice_pending());
        runtime.app.status = Status::Idle;

        let outcome = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome;

        assert!(matches!(outcome, QueueOutcome::Queued(_)), "{outcome:?}");
        assert!(!runtime.next_turn_ready());
        runtime.handle_native_input(Msg::Key(key(KeyCode::Esc)));
        assert!(!runtime.app.plan_choice_pending());
        assert!(runtime.next_turn_ready());
        runtime.handles.cancel();
    }

    /// A controller's prompt that plans while the session builds takes the plan choice it sent,
    /// as a person picks one in the dialog: queued next, replacing the run, or refused so the
    /// controller asks its own user. A steer the choice queued answers as queued.
    #[test_case(PromptAdmission::Queue, Some(PlanChoice::Queue), |outcome| matches!(outcome, QueueOutcome::Queued(_)) ; "queue")]
    #[test_case(PromptAdmission::Steer, Some(PlanChoice::Queue), |outcome| matches!(outcome, QueueOutcome::Queued(_)) ; "steer_answers_the_queue_lane_it_took")]
    #[test_case(PromptAdmission::Queue, Some(PlanChoice::Stop), |outcome| matches!(outcome, QueueOutcome::Replaced { .. }) ; "stop")]
    #[test_case(PromptAdmission::Queue, Some(PlanChoice::Ask), |outcome| matches!(outcome, QueueOutcome::Refused(QueueRefusal::PlanChoice)) ; "ask")]
    fn a_controller_plan_prompt_takes_its_plan_choice(
        admission: PromptAdmission,
        choice: Option<PlanChoice>,
        expected: fn(&QueueOutcome) -> bool,
    ) {
        let (mut runtime, ctx, _script) = running_runtime();
        runtime
            .control(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();
        runtime
            .app
            .execution_mode
            .as_ref()
            .unwrap()
            .store(Arc::new(AgentMode::Build));

        let outcome = runtime
            .control(
                |reply| chosen_submit(REMOTE_PROMPT, admission, choice, reply),
                &ctx,
            )
            .unwrap()
            .outcome;

        assert!(expected(&outcome), "{outcome:?}");
        assert!(!runtime.app.plan_choice_pending());
        let admitted = !matches!(outcome, QueueOutcome::Refused(_));
        assert_eq!(
            runtime.app.queue.pending_prompts().len(),
            usize::from(admitted)
        );
        runtime.handles.cancel();
    }

    /// A controller's prompt that plans while the session builds queues, as the Queue choice
    /// queues one, where the composer's asks a person to choose.
    #[test]
    fn a_controller_plan_prompt_queues_without_a_choice() {
        const CONTROLLER_PROMPT_UNLISTED: &str =
            "a controller's queued prompt must reach the queue";
        let (mut runtime, ctx, _script) = running_runtime();
        runtime
            .control(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();

        let outcome = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome;

        assert!(matches!(outcome, QueueOutcome::Queued(_)), "{outcome:?}");
        assert!(!runtime.app.plan_choice_pending());
        follow_until(
            &mut runtime,
            |runtime| !runtime.app.queue.pending_prompts().is_empty(),
            CONTROLLER_PROMPT_UNLISTED,
        );
        let prompts = runtime.app.queue.pending_prompts();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].admission, PromptAdmission::Queue);
        assert_eq!(prompts[0].mode, Some(StoredMode::Plan));
        runtime.handles.cancel();
    }

    /// A toggle the person makes after another controller picked the tab's mode reaches the
    /// next prompt, and the tab shows that mode in force once the prompt ran.
    #[test]
    fn a_toggle_after_a_controllers_pick_reaches_the_next_prompt() {
        const TOGGLE_LOST: &str = "the toggle after a controller's pick must reach the next run";
        let (mut runtime, ctx, script) = gated_runtime();
        runtime
            .control(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();
        runtime.follow_until(|app| app.state.mode == Mode::Plan);

        runtime.handle_native_input(Msg::Key(key(KeyCode::Tab)));
        runtime
            .own(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
            .unwrap();
        let request = script
            .requests
            .recv_timeout(REPLY_DEADLINE)
            .expect(NO_RUN_STARTED);
        script
            .responses
            .send(crate::app::tests::btw_reply(LOCAL_PROMPT))
            .unwrap();
        runtime.follow_until(|app| app.status == Status::Idle);
        let _ = runtime.sync_adopted_selection();

        assert!(
            !request
                .messages
                .iter()
                .filter_map(Message::first_text_content)
                .any(|text| text.contains(caudra_agent::prompt::PLAN_MODE_MARKER)),
            "{TOGGLE_LOST}"
        );
        assert_eq!(runtime.app.state.mode, Mode::Build, "{TOGGLE_LOST}");
        assert_eq!(
            runtime.app.execution_agent_mode(),
            AgentMode::Build,
            "{TOGGLE_LOST}"
        );
        runtime.handles.cancel();
    }

    /// Lands what the tab asked its session's runtime once the runtime answered.
    fn land_answers(runtime: &mut SessionRuntime) {
        for landing in runtime.app.take_pending_answers() {
            smol::block_on(landing)(&mut runtime.app);
        }
    }

    fn picks_modes(request: &SessionRequest) -> bool {
        matches!(
            request,
            SessionRequest::Command(SessionCommand::SetMode { .. })
        )
    }

    /// The session of a tab answers the mode the person picked late: meanwhile the loop goes
    /// on, and the tab shows the mode and plan the runtime selected once it answered.
    #[test]
    fn a_mode_pick_never_waits_on_the_loop_for_the_runtime() {
        const PICK_STALLED: &str = "a mode pick must not wait on the loop for its session's reply";
        const PICK_UNLANDED: &str = "the tab never showed the plan its session selected late";
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.state.mode = Mode::Build;
        runtime.app.state.plan = PlanState::None;
        let (release, gate) = flume::bounded::<()>(0);
        let held = runtime.app.session_runtime.take().map(|runtime| {
            Arc::new(Gated {
                runtime,
                gate,
                held: picks_modes,
            }) as Arc<dyn SessionControl>
        });
        runtime.app.session_runtime = held;
        let reload = tab_roots_only(Path::new(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let (picked, watchdog) = release_after(release);

        event_loop.sessions[0].handle_native_input(Msg::Key(key(KeyCode::Tab)));
        event_loop
            .ctx
            .replies
            .await_answers(&mut event_loop.sessions[0]);
        let _ = picked.send(());

        assert!(!watchdog.join().unwrap(), "{PICK_STALLED}");
        drive_while(&mut event_loop, |event_loop| {
            event_loop.sessions[0].app.state.plan.target().is_none()
        });
        assert!(
            event_loop.sessions[0].app.state.plan.target().is_some(),
            "{PICK_UNLANDED}"
        );
        event_loop.sessions.remove(0).handles.cancel();
    }

    /// A toggle into plan has the session's runtime pick the plan: the tab plans in it, and a
    /// controller's pick of plan mode later revises the same one.
    #[test]
    fn a_toggle_into_plan_plans_in_the_plan_the_runtime_picks() {
        const UNPICKED: &str =
            "a toggle into plan must plan in the plan the session's runtime picked";
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.state.mode = Mode::Build;
        runtime.app.state.plan = PlanState::None;

        runtime.handle_native_input(Msg::Key(key(KeyCode::Tab)));
        land_answers(&mut runtime);
        let picked = runtime.app.state.plan.target();
        let ModeSelected { mode, .. } = runtime
            .control(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();

        assert!(picked.is_some(), "{UNPICKED}");
        assert_eq!(mode.plan_target(), picked, "{UNPICKED}");
        runtime.handles.cancel();
    }

    /// Another controller's pick of another mode moves the tab's session to the model that
    /// mode was last left on.
    #[test]
    fn a_controllers_mode_pick_moves_to_the_modes_model() {
        const MODEL_KEPT: &str = "a controller's mode pick must move to that mode's model";
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.state.mode = Mode::Build;
        runtime
            .change_model_with(REASONING_MODEL, App::select_model, &ctx)
            .unwrap();
        runtime
            .app
            .prefs
            .select_model(StoredMode::Plan, LEFT_ON_MODEL);

        let ModeSelected { model, .. } = runtime
            .control(
                |reply| SessionCommand::SetMode {
                    mode: StoredMode::Plan,
                    plan: None,
                    model: ModeModel::Remembered,
                    reply,
                },
                &ctx,
            )
            .unwrap();

        assert_eq!(model.model.spec(), LEFT_ON_MODEL, "{MODEL_KEPT}");
        runtime.handles.cancel();
    }

    /// The tab a Clear-and-Implement leaves keeps the model in force: its plan went to a
    /// session of its own, and leaving plan for that never moves it to Build's model.
    #[test]
    fn the_tab_a_plan_handoff_leaves_keeps_the_plan_model() {
        const MODEL_MOVED: &str = "the tab a Clear-and-Implement leaves must keep the plan model";
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.state.mode = Mode::Build;
        runtime.handle_native_input(Msg::Key(key(KeyCode::Tab)));
        runtime
            .change_model_with(REASONING_MODEL, App::select_model, &ctx)
            .unwrap();
        runtime
            .app
            .prefs
            .select_model(StoredMode::Build, LEFT_ON_MODEL);

        runtime.app.consume_plan();
        runtime.commit_selection();
        settle(&runtime);
        while let Ok(envelope) = runtime.handles.agent_rx.try_recv() {
            drop(runtime.handle_agent(Box::new(envelope)));
        }

        assert_eq!(runtime.app.state.mode, Mode::Build);
        assert_eq!(
            runtime.app.session_selection.model, REASONING_MODEL,
            "{MODEL_MOVED}"
        );
        assert_eq!(
            runtime.app.state.model.spec(),
            REASONING_MODEL,
            "{MODEL_MOVED}"
        );
        runtime.handles.cancel();
    }

    #[test]
    fn queue_admission_refuses_unsettled_cancellation() {
        let (mut runtime, ctx, receiver) = queue_runtime();
        runtime.app.status = Status::Idle;
        runtime.app.cancelling_run = Some(runtime.app.run_id);
        let run_id = runtime.app.run_id;

        assert_eq!(
            runtime
                .own(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
                .unwrap()
                .outcome,
            QueueOutcome::Refused(QueueRefusal::Busy)
        );
        assert_eq!(runtime.app.run_id, run_id);
        assert!(receiver.claim_idle(generation(&runtime)).is_empty());
        runtime.handles.cancel();
    }

    #[test_case(PromptAdmission::Queue, false; "started")]
    #[test_case(PromptAdmission::Steer, true; "steered")]
    #[test_case(PromptAdmission::Interrupt, true; "replaced")]
    fn queue_submit_applies_the_native_effect_before_reply(
        admission: PromptAdmission,
        streaming: bool,
    ) {
        let (mut runtime, ctx, receiver) = queue_runtime();
        if !streaming {
            runtime.app.status = Status::Idle;
        }
        let before = runtime.app.run_id;
        let outcome = runtime
            .own(
                |reply| {
                    SessionCommand::Queue(QueueRequest::Submit {
                        prompt: QueuePrompt::Draft(queued_message(REMOTE_PROMPT)),
                        admission,
                        controller: Some(Controller {
                            id: ControllerId::generate(),
                            label: EARLIER_TITLE.into(),
                        }),
                        plan_choice: None,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap()
            .outcome;

        match admission {
            PromptAdmission::Queue => {
                let entry = &runtime.app.queue.snapshot_entries()[0];
                assert_eq!(
                    outcome,
                    QueueOutcome::Started {
                        id: entry.id,
                        run_id: before + 1
                    }
                );
            }
            PromptAdmission::Steer => {
                let entry = &runtime.app.queue.panel_entries()[0];
                assert_eq!(
                    outcome,
                    QueueOutcome::Steered(QueueReceipt {
                        id: entry.id,
                        position: 1
                    })
                );
                assert_eq!(runtime.app.run_id, before);
            }
            PromptAdmission::Interrupt => {
                let entry = &runtime.app.queue.panel_entries()[0];
                assert_eq!(
                    outcome,
                    QueueOutcome::Replaced {
                        id: entry.id,
                        run_id: before + 1
                    }
                );
                assert_eq!(entry.admission, Some(PromptAdmission::Interrupt));
            }
        }
        let claimed = receiver.claim_idle(generation(&runtime));
        assert!(
            matches!(claimed.as_slice(), [(_, QueueItem::Message { controller: Some(controller), .. })] if controller.label == EARLIER_TITLE)
        );
        runtime.handles.cancel();
    }

    #[test]
    fn queue_admission_and_batch_controls_keep_the_panel_and_dispatch_in_agreement() {
        let (mut runtime, ctx, script) = gated_runtime();
        pause_queue(&mut runtime, true, &ctx);
        let QueueOutcome::Queued(first) = runtime
            .control(|reply| queue_submit(REMOTE_PROMPT, reply), &ctx)
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        runtime
            .control(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
            .unwrap();

        assert!(
            runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::SetAdmission {
                        id: first.id,
                        expected_revision: None,
                        admission: PromptAdmission::Steer,
                        reply
                    }),
                    &ctx
                )
                .unwrap()
        );
        queue_agrees(&runtime);
        assert_eq!(
            runtime.app.queue.panel_entries()[0].admission,
            Some(PromptAdmission::Steer)
        );
        assert!(
            runtime
                .control(
                    |reply| SessionCommand::Queue(QueueRequest::SetAdmission {
                        id: first.id,
                        expected_revision: None,
                        admission: PromptAdmission::Queue,
                        reply
                    }),
                    &ctx
                )
                .unwrap()
        );
        runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::SetDelivery {
                        delivery: QueueDelivery::TogetherNextTurn,
                        expected_revision: None,
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap();

        queue_agrees(&runtime);
        assert_eq!(
            runtime.app.queue.delivery(),
            QueueDelivery::TogetherNextTurn
        );
        pause_queue(&mut runtime, false, &ctx);
        let request = script
            .requests
            .recv_timeout(REPLY_DEADLINE)
            .expect(NO_RUN_STARTED);
        let sent = serde_json::to_string(&request.messages).unwrap();
        assert_eq!(
            [REMOTE_PROMPT, LOCAL_PROMPT].map(|prompt| sent.contains(prompt)),
            [true; 2]
        );
        queue_agrees(&runtime);
        assert_eq!(runtime.app.queue.delivery(), QueueDelivery::Separate);
        runtime.handles.cancel();
    }

    fn queued_id(runtime: &mut SessionRuntime, ctx: &SpawnCtx, text: &str) -> QueueItemId {
        let QueueOutcome::Queued(receipt) = runtime
            .control(|reply| queue_submit(text, reply), ctx)
            .unwrap()
            .outcome
        else {
            panic!("{EXPECTED_QUEUED}");
        };
        receipt.id
    }

    /// A controller places, reads and sends on waiting prompts as the tab's own keys do.
    #[test]
    fn a_controller_places_reads_and_sends_waiting_prompts() {
        let (mut runtime, ctx, _script) = gated_runtime();
        runtime.handles.allow_next_turn(false);
        let first = queued_id(&mut runtime, &ctx, REMOTE_PROMPT);
        let second = queued_id(&mut runtime, &ctx, LOCAL_PROMPT);

        let expected_revision = Some(runtime.handles.queue.sender().revision().get());
        runtime
            .control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::Place {
                        id: second,
                        expected_revision,
                        before: Some(first),
                        reply,
                    })
                },
                &ctx,
            )
            .unwrap();
        let order: Vec<_> = runtime
            .app
            .queue
            .panel_entries()
            .iter()
            .map(|entry| entry.id)
            .collect();
        assert_eq!(order, [second, first]);
        let read = runtime
            .control(
                |reply| SessionCommand::Queue(QueueRequest::Get { id: first, reply }),
                &ctx,
            )
            .unwrap()
            .expect(EXPECTED_QUEUED);
        assert_eq!(read.message, REMOTE_PROMPT);

        assert!(runtime.app.queue.hold_item(first));
        let send = |runtime: &mut SessionRuntime| {
            let expected_revision = Some(runtime.handles.queue.sender().revision().get());
            runtime.control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::Release {
                        id: first,
                        expected_revision,
                        reply,
                    })
                },
                &ctx,
            )
        };
        send(&mut runtime).unwrap();
        let entries = runtime.app.queue.snapshot_entries();
        assert!(entries.iter().all(|entry| entry.lane != QueueLane::Held));
        assert!(entries.iter().any(|entry| entry.summary == REMOTE_PROMPT));
        assert!(matches!(
            send(&mut runtime),
            Err(ControlError::QueueRefused(QueueChangeRefusal::NotHeld))
        ));
        runtime.handles.cancel();
    }

    /// A controller's interrupt takes a waiting prompt over the running turn, and one it cannot
    /// take over is refused with why.
    #[test]
    fn a_controller_replaces_the_running_turn_with_a_waiting_prompt() {
        let (mut runtime, ctx, script) = gated_runtime();
        runtime
            .control(|reply| queue_submit(LOCAL_PROMPT, reply), &ctx)
            .unwrap();
        script
            .requests
            .recv_timeout(REPLY_DEADLINE)
            .expect(NO_RUN_STARTED);
        let waiting = queued_id(&mut runtime, &ctx, REMOTE_PROMPT);
        let replace = |runtime: &mut SessionRuntime, id| {
            let expected_revision = Some(runtime.handles.queue.sender().revision().get());
            runtime.control(
                |reply| {
                    SessionCommand::Queue(QueueRequest::SetAdmission {
                        id,
                        expected_revision,
                        admission: PromptAdmission::Interrupt,
                        reply,
                    })
                },
                &ctx,
            )
        };

        assert!(replace(&mut runtime, waiting).unwrap());

        let entries = runtime.app.queue.snapshot_entries();
        assert!(entries.iter().all(|entry| entry.id != waiting));
        assert!(matches!(
            replace(&mut runtime, waiting),
            Err(ControlError::QueueRefused(QueueChangeRefusal::Gone))
        ));
        runtime.handles.cancel();
    }

    /// A takeover of the waiting prompt `id` the tab serves for a controller attached to it.
    fn take_over(
        runtime: &mut SessionRuntime,
        ctx: &SpawnCtx,
        id: QueueItemId,
    ) -> Result<bool, ControlError> {
        runtime.own(
            |reply| {
                SessionCommand::Queue(QueueRequest::SetAdmission {
                    id,
                    expected_revision: None,
                    admission: PromptAdmission::Interrupt,
                    reply,
                })
            },
            ctx,
        )
    }

    /// Queues `text` as a prompt planning while the tab builds, which only a person's Plan
    /// choice can run.
    fn queued_planning(runtime: &mut SessionRuntime, ctx: &SpawnCtx, text: &str) -> QueueItemId {
        let built = queued_id(runtime, ctx, text);
        let (_, input, _) = queued_messages(runtime)
            .into_iter()
            .find(|(id, ..)| *id == built)
            .expect(EXPECTED_QUEUED);
        runtime.handles.queue.sender().remove_id(built);
        let planning = AgentInput {
            mode: AgentMode::Plan(PLAN_FILE.into()),
            ..input
        };
        runtime
            .handles
            .queue
            .push(QueueItem::prepared(
                planning,
                generation(runtime),
                PromptAdmission::Queue,
                None,
            ))
            .unwrap()
    }

    #[derive(Clone, Copy, Debug)]
    enum Refusal {
        Stopping,
        BeingRemoved,
        PlanChoice,
        Cancelling,
    }

    /// Queues [`REMOTE_PROMPT`] as the prompt `refusal` refuses: one planning while the tab
    /// builds for [`Refusal::PlanChoice`].
    fn queued_for(runtime: &mut SessionRuntime, ctx: &SpawnCtx, refusal: Refusal) -> QueueItemId {
        match refusal {
            Refusal::PlanChoice => queued_planning(runtime, ctx, REMOTE_PROMPT),
            Refusal::Stopping | Refusal::BeingRemoved | Refusal::Cancelling => {
                queued_id(runtime, ctx, REMOTE_PROMPT)
            }
        }
    }

    /// Puts the tab in the state that makes it refuse with `refusal`.
    fn refuse(runtime: &mut SessionRuntime, refusal: Refusal) {
        match refusal {
            Refusal::Stopping => runtime.handles.queue.fence_for_stop(),
            Refusal::BeingRemoved => assert!(runtime.handles.queue.fence()),
            Refusal::Cancelling => runtime.app.cancelling_run = Some(generation(runtime)),
            Refusal::PlanChoice => {}
        }
    }

    #[test_case(Refusal::Stopping, QueueChangeRefusal::Closed ; "a_stopping_session")]
    #[test_case(Refusal::BeingRemoved, QueueChangeRefusal::Closed ; "a_session_being_removed")]
    #[test_case(Refusal::PlanChoice, QueueChangeRefusal::PlanChoice ; "a_plan_choice")]
    #[test_case(Refusal::Cancelling, QueueChangeRefusal::Busy ; "a_stop_under_way")]
    fn a_refused_takeover_leaves_the_prompt_waiting_and_the_run_going(
        refusal: Refusal,
        expected: QueueChangeRefusal,
    ) {
        let (mut runtime, ctx, script) = running_runtime();
        runtime.app.status = Status::Streaming;
        let waiting = queued_for(&mut runtime, &ctx, refusal);
        refuse(&mut runtime, refusal);
        let cancelling = runtime.app.cancelling_run;

        let refused = take_over(&mut runtime, &ctx, waiting);

        let listed: Vec<_> = runtime
            .app
            .queue
            .snapshot_entries()
            .into_iter()
            .map(|entry| (entry.id, entry.lane))
            .collect();
        assert!(matches!(refused, Err(ControlError::QueueRefused(reason)) if reason == expected));
        assert_eq!(listed, [(waiting, QueueLane::Queue)]);
        assert_eq!(runtime.app.cancelling_run, cancelling);
        assert!(script.requests.try_recv().is_err());
        runtime.handles.queue.lift_fence();
        runtime.handles.cancel();
    }

    #[test_case(Refusal::Stopping, QueueChangeRefusal::Closed ; "a_stopping_session")]
    #[test_case(Refusal::BeingRemoved, QueueChangeRefusal::Closed ; "a_session_being_removed")]
    #[test_case(Refusal::PlanChoice, QueueChangeRefusal::PlanChoice ; "a_plan_choice")]
    fn a_refused_send_leaves_the_prompt_held(refusal: Refusal, expected: QueueChangeRefusal) {
        let (mut runtime, ctx, script) = running_runtime();
        runtime.app.status = Status::Streaming;
        let held = queued_for(&mut runtime, &ctx, refusal);
        assert!(runtime.app.queue.hold_item(held));
        refuse(&mut runtime, refusal);

        let refused = runtime.own(
            |reply| {
                SessionCommand::Queue(QueueRequest::Release {
                    id: held,
                    expected_revision: None,
                    reply,
                })
            },
            &ctx,
        );

        let listed: Vec<_> = runtime
            .app
            .queue
            .snapshot_entries()
            .into_iter()
            .map(|entry| (entry.id, entry.lane))
            .collect();
        assert!(matches!(refused, Err(ControlError::QueueRefused(reason)) if reason == expected));
        assert_eq!(listed, [(held, QueueLane::Held)]);
        assert!(script.requests.try_recv().is_err());
        runtime.handles.queue.lift_fence();
        runtime.handles.cancel();
    }

    /// A takeover with no run going keeps one copy of the prompt it took, waiting ahead of the
    /// queue for the tab to start it.
    #[test]
    fn a_takeover_with_no_run_going_keeps_one_copy_ahead_of_the_queue() {
        let (mut runtime, ctx, script) = gated_runtime();
        runtime.handles.allow_next_turn(false);
        let first = queued_id(&mut runtime, &ctx, LOCAL_PROMPT);
        let taken = queued_id(&mut runtime, &ctx, REMOTE_PROMPT);

        assert!(take_over(&mut runtime, &ctx, taken).unwrap());

        let listed: Vec<_> = runtime
            .app
            .queue
            .snapshot_entries()
            .into_iter()
            .map(|entry| (entry.id == first, entry.summary, entry.lane))
            .collect();
        assert_eq!(
            listed,
            [
                (true, LOCAL_PROMPT.to_owned(), QueueLane::Queue),
                (false, REMOTE_PROMPT.to_owned(), QueueLane::Interrupt),
            ]
        );
        assert!(script.requests.try_recv().is_err());
        runtime.handles.cancel();
    }

    #[derive(Clone, Copy, Debug)]
    enum AfterTheTake {
        Stopping,
        Cancelling,
    }

    /// A takeover the tab refuses only after it took the prompt puts it back under its id: held
    /// once the session takes no prompts, else where it waited, ahead of the `/compact` behind
    /// it.
    #[test_case(AfterTheTake::Stopping, QueueChangeRefusal::Closed, &[QueueLane::Queue, QueueLane::Queue, QueueLane::Compact, QueueLane::Held], 3 ; "held_once_the_session_stops")]
    #[test_case(AfterTheTake::Cancelling, QueueChangeRefusal::Busy, &[QueueLane::Queue, QueueLane::Queue, QueueLane::Queue, QueueLane::Compact], 1 ; "in_place_while_a_stop_is_under_way")]
    fn a_takeover_refused_after_the_take_puts_the_prompt_back(
        after: AfterTheTake,
        expected: QueueChangeRefusal,
        lanes: &[QueueLane],
        at: usize,
    ) {
        let (mut runtime, ctx, script) = running_runtime();
        runtime.app.status = Status::Streaming;
        queued_id(&mut runtime, &ctx, LOCAL_PROMPT);
        let waiting = queued_id(&mut runtime, &ctx, REMOTE_PROMPT);
        queued_id(&mut runtime, &ctx, EDITED_PROMPT);
        runtime.handles.queue.compact(None, None).unwrap();
        let taken = runtime.app.take_for_controller_takeover(waiting).unwrap();
        match after {
            AfterTheTake::Stopping => runtime.handles.queue.fence_for_stop(),
            AfterTheTake::Cancelling => runtime.app.cancelling_run = Some(generation(&runtime)),
        }

        let refused = runtime.app.take_over_for_controller(waiting, taken);

        let (ids, listed): (Vec<_>, Vec<_>) = runtime
            .app
            .queue
            .snapshot_entries()
            .into_iter()
            .map(|entry| (entry.id, entry.lane))
            .unzip();
        assert!(matches!(refused, Err(ControlError::QueueRefused(reason)) if reason == expected));
        assert_eq!(listed, lanes);
        assert_eq!(ids.iter().position(|id| *id == waiting), Some(at));
        assert!(script.requests.try_recv().is_err());
        runtime.handles.queue.lift_fence();
        runtime.handles.cancel();
    }

    #[test_case(false; "unavailable")]
    #[test_case(true; "running")]
    fn learner_command_reports_whether_the_runtime_took_the_request(running: bool) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (handle, probe) = LearnerHandle::detached(LEARNER_PROJECT);
        runtime_learner(&runtime.app)
            .expect(NO_LEARNER_SLOT)
            .store(running.then(|| Arc::new(handle)));

        assert_eq!(
            runtime
                .control(|reply| SessionCommand::RunLearner { reply }, &ctx)
                .unwrap(),
            running
        );
        assert_eq!(probe.asked_to_run_now(), running);
        runtime.handles.cancel();
    }

    #[test]
    fn conversation_switch_preserves_the_main_streaming_gate() {
        let (mut runtime, ctx, _script) = running_runtime();

        switch_main_thinking_off(&mut runtime, &ctx);

        assert_eq!(
            runtime_cancels(&runtime.handles)
                .control()
                .live
                .take_pending()
                .and_then(|change| change.thinking),
            Some(ThinkingConfig::Off)
        );
        runtime.handles.cancel();
    }

    #[test]
    fn a_main_switch_while_idle_leaves_the_next_run_alone() {
        let (mut runtime, ctx, sent) = reasoning_runtime(false);
        runtime.commit_selection();
        let selected = runtime
            .control(
                |reply| SessionCommand::SetThinking {
                    thinking: SELECTED_THINKING.into(),
                    reply,
                },
                &ctx,
            )
            .unwrap();

        switch_main_thinking_off(&mut runtime, &ctx);
        send_from_composer(&mut runtime, &ctx, LOCAL_PROMPT);

        let (thinking, _) = sent.recv_timeout(REPLY_DEADLINE).expect(NO_REASONING_SENT);
        assert_eq!(thinking, selected, "{IDLE_SWITCH_REACHED_RUN}");
        runtime.handles.cancel();
    }

    fn switch_main_thinking_off(runtime: &mut SessionRuntime, ctx: &SpawnCtx) {
        runtime
            .control(
                |reply| SessionCommand::Conversation {
                    task_id: None,
                    command: LiveCommand::Switch(Box::new(SettingsChange::thinking(
                        ThinkingConfig::Off,
                    ))),
                    reply,
                },
                ctx,
            )
            .unwrap();
    }

    #[test]
    fn conversation_retry_wakes_only_the_selected_task() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let selected = ConversationControl::default();
        let other = ConversationControl::default();
        let selected_wait = selected.retry_now.listen();
        let other_wait = other.retry_now.listen();
        runtime
            .app
            .subagent_controls
            .insert(LIVE_TASK.into(), selected);
        runtime
            .app
            .subagent_controls
            .insert(OTHER_TASK.into(), other);

        runtime
            .own(
                |reply| SessionCommand::Conversation {
                    task_id: Some(LIVE_TASK.into()),
                    command: LiveCommand::RetryNow,
                    reply,
                },
                &ctx,
            )
            .unwrap();

        smol::block_on(future::race(selected_wait, async {
            Timer::after(REPLY_DEADLINE).await;
            panic!("{NO_RETRY_WAKE}");
        }));
        assert_eq!(smol::block_on(future::poll_once(other_wait)), None);
        runtime.handles.cancel();
    }

    #[test]
    fn a_stopped_task_switch_reaches_the_runtime_and_the_record() {
        const KEPT_FOR_CONTINUATION: &str =
            "a stopped task's switch must reach the store its next continuation reads";
        let (mut runtime, ctx) = idle_runtime_with_context();
        let history = runtime_history(&runtime.app).unwrap();
        history.reserve(OTHER_TASK).unwrap().complete(Vec::new());

        runtime
            .control(
                |reply| SessionCommand::Conversation {
                    task_id: Some(OTHER_TASK.into()),
                    command: LiveCommand::Switch(Box::new(SettingsChange::thinking(
                        ThinkingConfig::Off,
                    ))),
                    reply,
                },
                &ctx,
            )
            .unwrap();

        let switched = Some(StoredThinking::from(ThinkingConfig::Off));
        let held = history.snapshot().records()[OTHER_TASK]
            .spec()
            .and_then(|spec| spec.thinking.clone());
        assert_eq!(held, switched, "{KEPT_FOR_CONTINUATION}");
        runtime.handles.cancel();
    }

    /// Requests to a tab's runtime answer in the order they arrive.
    #[test]
    fn a_tabs_runtime_answers_requests_in_arrival_order() {
        let (mut runtime, ctx) = paused_runtime();

        let positions = [EARLIER_TITLE, LATER_TITLE].map(|text| {
            match runtime
                .control(|reply| queue_submit(text, reply), &ctx)
                .unwrap()
                .outcome
            {
                QueueOutcome::Queued(receipt) => receipt.position,
                outcome => panic!("{outcome:?}"),
            }
        });

        assert_eq!(positions, [1, 2]);
        let texts: Vec<_> = queued_messages(&runtime)
            .into_iter()
            .map(|(_, input, _)| input.message)
            .collect();
        assert_eq!(texts, [EARLIER_TITLE, LATER_TITLE]);
        runtime.handles.cancel();
    }

    /// A controller that took the tab's control before the tab's own respawn of the same
    /// session still reaches the session's runtime after it.
    #[test]
    fn a_controller_reaches_the_runtime_across_the_tabs_own_respawn() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let controller = runtime.handles.runtime_control();
        let run_id = runtime.app.run_id;

        runtime
            .own(
                |reply| SessionCommand::Transition {
                    transition: Transition::Restore {
                        history: Vec::new(),
                        rewrite_generation: 0,
                        model: None,
                    },
                    reply,
                },
                &ctx,
            )
            .unwrap();
        let (reply, titled) = ControlReply::channel();
        controller
            .request(
                SessionCommand::SetTitle {
                    title: LATER_TITLE.into(),
                    reply,
                }
                .into(),
            )
            .unwrap();

        assert_eq!(runtime.app.run_id, run_id + 1);
        assert!(matches!(titled.recv_timeout(REPLY_DEADLINE), Ok(Ok(()))));
        runtime.follow_until(|app| app.state.session.title == LATER_TITLE);
        runtime.handles.cancel();
    }

    #[test]
    fn input_and_compact_controls_keep_the_native_queue_and_shell_preamble() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (queue, receiver) = shared_queue::queue();
        runtime.handles.queue = queue;
        let generation = generation(&runtime);
        let mut input = runtime.app.build_agent_input(&QueuedMessage {
            text: INPUT_TEXT.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        });
        input.preamble.push(Message::user(INPUT_PREAMBLE.into()));
        runtime
            .app
            .shell
            .push_result(Message::user(SHELL_RESULT.into()));

        runtime
            .own(
                |reply| SessionCommand::SendInput {
                    input: Box::new(input),
                    reply,
                },
                &ctx,
            )
            .unwrap();
        runtime
            .own(|reply| SessionCommand::Compact { reply }, &ctx)
            .unwrap();

        let first = receiver.claim_idle(generation);
        let [
            (
                _,
                QueueItem::Message {
                    input,
                    run_id: queued_run,
                    admission,
                    displayed,
                    ..
                },
            ),
        ] = first.as_slice()
        else {
            panic!("prepared input did not enter the queue");
        };
        assert_eq!(input.message, INPUT_TEXT);
        assert_eq!(*queued_run, generation);
        assert_eq!(*admission, PromptAdmission::Queue);
        assert!(*displayed);
        assert_eq!(
            input
                .preamble
                .iter()
                .map(Message::user_text)
                .collect::<Vec<_>>(),
            [Some(SHELL_RESULT), Some(INPUT_PREAMBLE)]
        );
        assert!(runtime.app.shell.drain_results().is_empty());
        let second = receiver.claim_idle(generation);
        assert!(
            matches!(second.as_slice(), [(_, QueueItem::Compact { run_id: queued, .. })] if *queued == generation)
        );
        assert!(runtime.handles.queue.sender().is_empty());
        runtime.handles.cancel();
    }

    #[test_case(false; "command_line_override")]
    #[test_case(true; "active_run")]
    fn profile_control_preserves_state_when_switch_is_blocked(busy: bool) {
        let (mut runtime, mut ctx) = idle_runtime_with_context();
        let profile = runtime.app.state.system_prompt_profile_name.clone();
        let run_id = runtime.app.run_id;
        let expected = if busy {
            runtime.app.status = Status::Streaming;
            PROFILE_BUSY
        } else {
            ctx.prompt_profile_override = Some(profile.clone());
            PROFILE_FIXED
        };

        let result = runtime.own(
            |reply| SessionCommand::Transition {
                transition: Transition::Profile {
                    name: PREVIOUS_PROFILE.into(),
                    profile: None,
                },
                reply,
            },
            &ctx,
        );

        assert!(matches!(result, Err(ControlError::Failed(reason)) if reason == expected));
        assert_eq!(runtime.app.state.system_prompt_profile_name, profile);
        assert_eq!(runtime.app.run_id, run_id);
        runtime.handles.cancel();
    }

    #[test]
    fn profile_control_respawns_once_and_keeps_its_controllers() {
        let (mut runtime, ctx) = idle_runtime_with_context();
        runtime.app.state.system_prompt_profile_name = PREVIOUS_PROFILE.into();
        runtime.app.state.system_prompt_profile = Some(Arc::new(SystemPromptProfile::builtin(
            PREVIOUS_PROFILE,
            PREVIOUS_PROFILE,
            String::new(),
            PREVIOUS_PROFILE,
        )));
        let run_id = runtime.app.run_id;
        let controller = runtime.handles.runtime_control();

        runtime
            .own(
                |reply| SessionCommand::Transition {
                    transition: Transition::Profile {
                        name: BUILTIN_PROFILE_NAME.into(),
                        profile: None,
                    },
                    reply,
                },
                &ctx,
            )
            .unwrap();

        assert_eq!(
            runtime.app.state.system_prompt_profile_name,
            BUILTIN_PROFILE_NAME
        );
        assert!(runtime.app.state.system_prompt_profile.is_none());
        assert_eq!(runtime.app.run_id, run_id + 1);
        let (reply, response) = ControlReply::channel();
        controller
            .request(
                SessionCommand::SetTitle {
                    title: LOCAL_TITLE.into(),
                    reply,
                }
                .into(),
            )
            .unwrap();
        assert!(matches!(
            runtime.follow_until_answered(&response, &ctx),
            Ok(())
        ));
        runtime.follow_until(|app| app.state.session.title == LOCAL_TITLE);
        runtime.handles.cancel();
    }

    /// A tab over a host whose sessions it holds the slots of in place, or one that joined the
    /// sessions the host owns when `joined`.
    #[cfg(unix)]
    fn hosted_runtime(joined: bool) -> (SessionRuntime, SpawnCtx) {
        idle_runtime_configured(|ctx| {
            ctx.opener = opener_hosted(ctx.storage.clone(), test_model(), joined);
        })
    }

    /// The boundary the session opened for `transition` the tab made, as long as a reply may
    /// take.
    #[cfg(unix)]
    fn boundary_of(
        runtime: &mut SessionRuntime,
        ctx: &SpawnCtx,
        transition: Transition,
    ) -> Option<SessionSnapshot> {
        let watcher = runtime.handles.events.subscribe();
        let receipt = runtime
            .own(
                |reply| SessionCommand::Transition { transition, reply },
                ctx,
            )
            .unwrap();
        smol::block_on(future::or(
            async {
                while let Ok(event) = watcher.recv_event_async().await {
                    if let SessionEvent::Boundary(snapshot) = event
                        && snapshot.first_run_id == receipt.boundary_run_id
                    {
                        return Some(snapshot);
                    }
                }
                None
            },
            async {
                Timer::after(REPLY_DEADLINE).await;
                None
            },
        ))
    }

    /// A local `/cd` moves the session there, whether its tab holds the session's slot or
    /// joined a session its host owns.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_local_cd_moves_the_session_wherever_it_runs(joined: bool) {
        let (mut runtime, ctx) = hosted_runtime(joined);
        let destination = tempfile::tempdir().unwrap();
        let cwd = canonical_cwd(destination.path()).unwrap();
        let moved = Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
            cwd: cwd.clone(),
            permissions: PermissionsConfig::default(),
        }));

        let boundary = boundary_of(&mut runtime, &ctx, moved);
        runtime.handles.cancel();

        assert_eq!(
            boundary.and_then(|snapshot| snapshot.cwd),
            Some(cwd),
            "{MOVE_NOT_TAKEN}"
        );
    }

    /// A profile switch reaches the session, whether its tab holds the session's slot or
    /// joined a session its host owns.
    #[cfg(unix)]
    #[test_case(false ; "in_place")]
    #[test_case(true ; "joined")]
    fn a_profile_switch_reaches_the_session_wherever_it_runs(joined: bool) {
        let (mut runtime, ctx) = hosted_runtime(joined);
        runtime.app.state.system_prompt_profile_name = PREVIOUS_PROFILE.into();
        let switched = Transition::Profile {
            name: BUILTIN_PROFILE_NAME.into(),
            profile: None,
        };

        let boundary = boundary_of(&mut runtime, &ctx, switched);
        runtime.handles.cancel();

        assert!(boundary.is_some(), "{MOVE_NOT_TAKEN}");
        assert_eq!(
            runtime.app.state.system_prompt_profile_name,
            BUILTIN_PROFILE_NAME
        );
    }
}
