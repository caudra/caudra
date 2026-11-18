//! The session's side of its automation runtime: what the runtime hears from this session,
//! whether it could take in the turn a `next` delivery asks for, which its runtime starts, and
//! the controls its saves keep. The session's
//! `SessionRuntimes` owns the runtime and its signal tally; the link holds the running
//! automations, whose handle still reads the final mirror once the runtime has stopped, so the
//! last save keeps its counters.
//!
//! It also hosts `/automations`: the inspector, the chip, and the failure flash. Every request
//! goes out from a task of its own and its answer lands on a later tick, so the loop never
//! waits on the runtime.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use caudra_agent::GoalResult;
use caudra_agent::automation::busy::pause_reason;
pub(crate) use caudra_agent::automation::frontend::InputWait;
pub(super) use caudra_agent::automation::frontend::run_end;
use caudra_agent::automation::frontend::{
    autopilot_view, goal_finished, goal_stalled, mode_name, needs_input, profile_armings,
};
use caudra_agent::automation::handle::AutomationHandle;
use caudra_agent::peers::{AssignedWork, WorkPause, WorkReported, WorkState};
use caudra_agent::permissions::AutopilotNote;
use caudra_agent::session::control::{AutomationControl, AutomationFuture};
use caudra_agent::session::{ObservedSession, SessionAutomations};
use caudra_automation::event::{
    GoalView, HeldWork, InputKind, PausedWork, SessionStatus, SessionView, StartedBy, TurnOutcome,
    WorkView,
};
use caudra_automation::request::{
    AutomationError, AutomationRequest, AutomationResponse, SessionSignal,
};
use caudra_automation::snapshot::{
    ArmOrigin, AutomationEvent, AutomationState, FiringStatus, FiringSummary, PauseSource,
    SettleBlocker,
};
use caudra_automation::untrusted::Untrusted;
use caudra_config::{Feature, ToolKey};
use caudra_providers::{AutomationEventOrigin, Message, PeerMessageOrigin};
use caudra_storage::id::SessionId;
use serde_json::Value;
use tracing::{debug, warn};

use super::{AUTOMATION_NOTICE_PREFIX, App, PendingInput};
use crate::components::automation_inspector::AutomationAction;
use crate::components::command::words::{ARM_ARG, DISARM_ARG};
use crate::components::document_view::COPIED_SELECTION;
use crate::components::status_bar::AutomationChip;
use crate::components::{Action, Overlay, Status, escape_terminal_controls};
use crate::repaint::{Cadence, Dirty};

pub(super) const UNAVAILABLE_MSG: &str = "Automations are unavailable in this session";
pub(super) const AUTOMATIONS_USAGE: &str = "Usage: /automations [arm NAME [{json}] | disarm NAME]";
pub(super) const ARGS_NOT_JSON: &str = "Automation args are not valid JSON: ";
pub(super) const ARMED_PREFIX: &str = "Armed ";
pub(super) const DISARMED_PREFIX: &str = "Disarmed ";
pub(super) const ARMS_ONCE_SAVED: &str = " arms once this session is saved";
pub(super) const FAILED_AT_LINE: &str = " failed at line ";
const FAILED: &str = " failed";
pub(super) const INSPECTOR_HINT: &str = " (/automations)";
/// How often one automation's failures may flash.
const FAILURE_FLASH_INTERVAL: Duration = Duration::from_secs(60);
#[cfg(test)]
const REPLY_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const REPLY_MISSING: &str = "the automation runtime must answer a request in flight";

/// The session's running automations, and what only the TUI keeps of them.
#[derive(Default)]
pub(crate) struct AutomationLink {
    automations: Option<Served>,
    /// The consumer groups the session takes work from, as its peer registration last had them.
    groups: Vec<String>,
    /// The item a run took in, and the paused items the history last answered with, both moved
    /// at once by each outcome the session reports.
    work: WorkView,
    replies: Replies,
    /// Failed firings since the inspector was last opened, for the chip.
    unseen_failures: usize,
    /// When each automation's failure last flashed.
    failure_flashes: HashMap<String, Instant>,
}

/// A host's automations as a remote tab reads them: the mirror its copy keeps, and the control
/// its requests and signals go out through.
pub(crate) struct RemoteAutomations {
    pub(crate) session_id: SessionId,
    pub(crate) state: Arc<ArcSwapOption<AutomationState>>,
    pub(crate) control: Arc<dyn AutomationControl>,
}

/// The automations a link serves.
enum Served {
    /// The runtime runs in the tab's process, and the tab observes the session for it.
    Local(Arc<SessionAutomations>),
    /// A host runs it, and the host's own client observes the session for it.
    Remote(RemoteAutomations),
}

impl Served {
    fn session_id(&self) -> SessionId {
        match self {
            Self::Local(automations) => automations.handle().session_id(),
            Self::Remote(remote) => remote.session_id,
        }
    }

    /// Whether the session runs automations: a host's copy holds a mirror only while it does.
    fn running(&self) -> bool {
        match self {
            Self::Local(_) => true,
            Self::Remote(remote) => remote.state.load().is_some(),
        }
    }

    fn state(&self) -> Option<Arc<AutomationState>> {
        match self {
            Self::Local(automations) => Some(automations.handle().state()),
            Self::Remote(remote) => remote.state.load_full(),
        }
    }

    /// The mirror once the runtime booted, `None` while it boots. A host sends one only then.
    fn booted(&self) -> Option<Arc<AutomationState>> {
        match self {
            Self::Local(automations) => {
                let handle = automations.handle();
                handle.is_booted().then(|| handle.state())
            }
            Self::Remote(remote) => remote.state.load_full(),
        }
    }

    fn ask(&self, request: AutomationRequest) -> AutomationFuture {
        match self {
            Self::Local(automations) => automations.handle().automation_control(request),
            Self::Remote(remote) => remote.control.automation_control(request),
        }
    }

    fn signal(&self, signal: SessionSignal) {
        match self {
            Self::Local(automations) => automations.handle().automation_signal(signal),
            Self::Remote(remote) => remote.control.automation_signal(signal),
        }
    }
}

/// Where an answer lands: in the inspector, or as a flash for the command that asked.
enum ReplyTo {
    Inspector,
    Command,
}

/// The runtime's answer to `request`, from the session whose runtime gave it.
struct AutomationReply {
    session_id: SessionId,
    to: ReplyTo,
    request: AutomationRequest,
    result: Result<AutomationResponse, AutomationError>,
}

/// The channel answers come back through, drained each tick.
struct Replies {
    tx: flume::Sender<AutomationReply>,
    rx: flume::Receiver<AutomationReply>,
}

impl Default for Replies {
    fn default() -> Self {
        let (tx, rx) = flume::unbounded();
        Self { tx, rx }
    }
}

impl Replies {
    /// Whether a request is in flight: its task holds a sender until it has answered.
    fn awaited(&self) -> bool {
        self.rx.sender_count() > 1
    }
}

impl AutomationLink {
    pub(crate) fn new(automations: Arc<SessionAutomations>) -> Self {
        Self {
            automations: Some(Served::Local(automations)),
            ..Self::default()
        }
    }

    pub(crate) fn remote(automations: RemoteAutomations) -> Self {
        Self {
            automations: Some(Served::Remote(automations)),
            ..Self::default()
        }
    }

    /// Whether the link serves `current`, the automations the session runs now.
    pub(crate) fn serves(&self, current: Option<&Arc<SessionAutomations>>) -> bool {
        match (&self.automations, current) {
            (Some(Served::Local(served)), Some(current)) => Arc::ptr_eq(served, current),
            (served, current) => served.is_none() && current.is_none(),
        }
    }

    /// Whether the link serves the automations of the copy `remote` reads.
    pub(crate) fn serves_remote(&self, remote: &RemoteAutomations) -> bool {
        matches!(&self.automations, Some(Served::Remote(served))
            if served.session_id == remote.session_id && Arc::ptr_eq(&served.state, &remote.state))
    }

    /// Whether `automation`'s failure may flash at `now`: once a minute at most, each.
    fn failure_flash_due(&mut self, automation: &str, now: Instant) -> bool {
        if self
            .failure_flashes
            .get(automation)
            .is_some_and(|last| now.duration_since(*last) < FAILURE_FLASH_INTERVAL)
        {
            return false;
        }
        self.failure_flashes.insert(automation.to_owned(), now);
        true
    }
}

impl App {
    /// The automations serving this session while it runs any, never ones a session change
    /// left behind.
    fn served_automations(&self) -> Option<&Served> {
        self.automation
            .automations
            .as_ref()
            .filter(|served| served.session_id() == self.state.session.id && served.running())
    }

    /// The automations running in this process for this session, which the tab observes it for.
    pub(super) fn session_automations(&self) -> Option<&Arc<SessionAutomations>> {
        match self.served_automations()? {
            Served::Local(automations) => Some(automations),
            Served::Remote(_) => None,
        }
    }

    /// The runtime running in this process for this session.
    pub(super) fn automation_handle(&self) -> Option<&AutomationHandle> {
        self.session_automations()
            .map(|automations| automations.handle())
    }

    pub(crate) fn has_automations(&self) -> bool {
        self.served_automations().is_some()
    }

    /// The mirror the session's runtime published.
    pub(super) fn automation_state(&self) -> Option<Arc<AutomationState>> {
        self.served_automations().and_then(Served::state)
    }

    fn signal_automations(&self, signal: SessionSignal) {
        if let Some(served) = self.served_automations() {
            served.signal(signal);
        }
    }

    /// The session as automation events show it. `held_messages` and `name` come from the peer
    /// registration, as do the groups and paused work it last handed over; `since` is when the
    /// status began, in unix seconds.
    pub(crate) fn automation_facts(
        &self,
        held_messages: bool,
        name: Option<String>,
        since: i64,
    ) -> SessionView {
        SessionView {
            id: self.state.session.id.to_string(),
            title: Untrusted::text(self.state.session.title.clone()),
            name,
            mode: mode_name(&self.execution_agent_mode()).into(),
            status: self.automation_status(held_messages),
            status_since: since,
            goal: self.state.goal.snapshot().map(|goal| GoalView {
                condition: goal.condition.to_string(),
                evaluations: goal.evaluations,
            }),
            autopilot: autopilot_view(Some(&self.state.autopilot), self.autopilot_wait().is_some()),
            cost: self.state.cost,
            groups: self.automation.groups.clone(),
            work: self.automation.work.clone(),
        }
    }

    /// The consumer groups `session.groups` shows, as the peer registration has them now.
    pub(crate) fn set_automation_groups(&mut self, groups: Vec<String>) {
        self.automation.groups = groups;
    }

    /// Messaging is off: the session takes work from no group and holds or paused none it could
    /// still report on, and the inspector marks no session online.
    pub(crate) fn clear_automation_peer_facts(&mut self) {
        self.automation.groups.clear();
        self.automation.work = WorkView::default();
        self.automation_inspector.set_online(HashSet::new());
    }

    /// Whether the inspector is open, listing other sessions for the live peer directory to
    /// mark online.
    pub(crate) fn automation_inspector_open(&self) -> bool {
        self.automation_inspector.is_open()
    }

    /// The sessions the live peer directory lists, by id, which the inspector marks online.
    pub(crate) fn set_automation_online(&mut self, sessions: HashSet<String>) {
        self.automation_inspector.set_online(sessions);
    }

    /// The paused items `session.work` shows, of the work the history answered this session
    /// holds or paused. The item a run holds comes from the run instead.
    pub(crate) fn set_automation_paused_work(&mut self, items: &[AssignedWork]) {
        self.automation.work.paused = items.iter().filter_map(paused_work).collect();
    }

    /// The status peers see: held messages count as needing input, a ready plan does not.
    fn automation_status(&self, held_messages: bool) -> SessionStatus {
        if held_messages || self.needs_input() {
            SessionStatus::NeedsInput
        } else if self.status == Status::Streaming || self.waiting_for_background() {
            SessionStatus::Working
        } else {
            SessionStatus::Idle
        }
    }

    /// What the session waits on a person for, the run's own prompts first. A ready plan and
    /// held messages come last: neither stops a run. A card autopilot is deciding waits on no
    /// one, and one it left to the user waits as `Autopilot`.
    pub(crate) fn input_wait(&self, held_messages: bool) -> Option<InputWait> {
        if self.permission_prompt.is_open()
            && let Some(input) = card_wait(
                self.permission_prompt.autopilot_note(),
                InputKind::Permission,
            )
        {
            return Some(InputWait {
                input,
                tool: self
                    .permission_prompt
                    .tool()
                    .filter(|tool| !matches!(tool, ToolKey::Wildcard))
                    .map(|tool| tool.to_string()),
            });
        }
        let question = self.question_card_wait();
        let plan = (self.status != Status::Streaming && self.plan_form_active())
            .then(|| card_wait(self.plan_form.autopilot_note(), InputKind::Plan))
            .flatten();
        let input = question
            .or_else(|| (self.pending_input != PendingInput::None).then_some(InputKind::Auth))
            .or_else(|| self.float_mgr.needs_input().then_some(InputKind::Plugin))
            .or(plan)
            .or_else(|| held_messages.then_some(InputKind::Messages))?;
        Some(InputWait { input, tool: None })
    }

    /// The mirror already holds what an event announces: an open inspector re-reads it, and the
    /// chip follows it.
    pub(crate) fn handle_automation_event(&mut self, event: AutomationEvent) -> Dirty {
        match event {
            // The session's runtime answers it, having saved the record itself.
            AutomationEvent::SaveSession => {}
            AutomationEvent::Notice {
                automation, text, ..
            } => self.flash(format!(
                "{AUTOMATION_NOTICE_PREFIX} {}: {}",
                escape_terminal_controls(&automation),
                escape_terminal_controls(&text)
            )),
            AutomationEvent::Firing { firing, .. } => {
                if firing.status == FiringStatus::Failed {
                    self.automation_failed(&firing);
                }
                self.sync_automation_inspector();
            }
            AutomationEvent::Session(_)
            | AutomationEvent::Automation(_)
            | AutomationEvent::Outbox(_) => self.sync_automation_inspector(),
        }
        let _ = self.refresh_automation_chip();
        Dirty::YES
    }

    fn sync_automation_inspector(&mut self) {
        if !self.automation_inspector.is_open() {
            return;
        }
        let Some(state) = self.automation_state() else {
            return;
        };
        for request in self.automation_inspector.sync(state) {
            self.request_automations(ReplyTo::Inspector, request);
        }
    }

    /// A failure counts on the chip until the inspector shows it, and flashes at most once a
    /// minute per automation.
    fn automation_failed(&mut self, firing: &FiringSummary) {
        if !self.automation_inspector.is_open() {
            self.automation.unseen_failures += 1;
        }
        if self
            .automation
            .failure_flash_due(&firing.automation, Instant::now())
        {
            self.flash(failure_flash(firing));
        }
    }

    /// `[auto · N]` counts what the mirror holds armed, and the failures nobody has looked at.
    fn refresh_automation_chip(&mut self) -> Dirty {
        let armed = self.automation_state().map_or(0, |state| {
            state
                .automations
                .iter()
                .filter(|automation| automation.armed.is_some())
                .count()
        });
        self.status_bar.set_automations(AutomationChip {
            armed,
            unseen_failures: self.automation.unseen_failures,
        })
    }

    /// Lands the runtime's answers, asks again for what the inspector reads on the clock, and
    /// keeps the chip on the mirror: a session change replaces the runtime without an event to
    /// say so.
    pub(super) fn poll_automations(&mut self) -> Dirty {
        let mut dirty = self.open_booted_inspector();
        while let Ok(reply) = self.automation.replies.rx.try_recv() {
            self.land_automation_reply(reply);
            dirty = Dirty::YES;
        }
        self.reread_automations(Instant::now());
        dirty | self.refresh_automation_chip()
    }

    /// Opens the inspector that waited for the runtime's boot, once the runtime booted.
    fn open_booted_inspector(&mut self) -> Dirty {
        if !self.automation_inspector.awaits_boot() {
            return Dirty::NO;
        }
        let Some(state) = self.served_automations().and_then(Served::booted) else {
            return Dirty::NO;
        };
        for request in self.automation_inspector.booted(state) {
            self.request_automations(ReplyTo::Inspector, request);
        }
        Dirty::YES
    }

    /// Sends what the inspector reads again at `now`: another session's selected automation.
    fn reread_automations(&mut self, now: Instant) {
        if let Some(request) = self.automation_inspector.poll(now) {
            self.request_automations(ReplyTo::Inspector, request);
        }
    }

    /// A request in flight is looked at on the pending frame, so its answer lands promptly
    /// rather than on the inspector's one-second clock.
    pub(super) fn automation_cadence(&self) -> Cadence {
        Cadence::when(
            self.automation.replies.awaited() || self.automation_inspector.awaits_boot(),
            Cadence::PENDING,
        )
    }

    /// Blocks until the runtime answers a request in flight, lands the answer, and hands back
    /// the request it answered.
    #[cfg(test)]
    pub(crate) fn await_automation_reply(&mut self) -> AutomationRequest {
        let reply = self
            .automation
            .replies
            .rx
            .recv_timeout(REPLY_WAIT)
            .expect(REPLY_MISSING);
        let request = reply.request.clone();
        self.land_automation_reply(reply);
        request
    }

    /// Sends `request` from a task of its own; the answer comes back through the replies.
    fn request_automations(&mut self, to: ReplyTo, request: AutomationRequest) {
        let Some(served) = self.served_automations() else {
            self.flash(UNAVAILABLE_MSG.into());
            return;
        };
        let (session_id, asking) = (served.session_id(), served.ask(request.clone()));
        let replies = self.automation.replies.tx.clone();
        smol::spawn(async move {
            let result = asking.await;
            let _ = replies.send(AutomationReply {
                session_id,
                to,
                request,
                result,
            });
        })
        .detach();
    }

    fn land_automation_reply(&mut self, reply: AutomationReply) {
        if reply.session_id != self.state.session.id {
            debug!(
                reply_session = %reply.session_id,
                session_id = %self.state.session.id,
                "automation answer for a session this tab has left dropped"
            );
            return;
        }
        match reply.to {
            ReplyTo::Inspector => {
                let action = self
                    .automation_inspector
                    .apply_response(&reply.request, reply.result);
                self.handle_automation_action(action);
            }
            ReplyTo::Command => self.report_automation_command(&reply.request, reply.result),
        }
    }

    /// What `/automations arm` or `disarm` came to, in one short flash.
    fn report_automation_command(
        &mut self,
        request: &AutomationRequest,
        result: Result<AutomationResponse, AutomationError>,
    ) {
        let snapshot = match result {
            Ok(AutomationResponse::Automation(snapshot)) => snapshot,
            Ok(response) => {
                warn!(?request, ?response, "unexpected automation reply");
                return;
            }
            Err(error) => {
                self.flash(escape_terminal_controls(&error.to_string()));
                return;
            }
        };
        let name = escape_terminal_controls(&snapshot.name);
        self.flash(match (request, snapshot.armed) {
            (AutomationRequest::Disarm { .. }, _) => format!("{DISARMED_PREFIX}{name}"),
            (_, Some(_)) => format!("{ARMED_PREFIX}{name}"),
            (_, None) => format!("{name}{ARMS_ONCE_SAVED}"),
        });
    }

    /// `/automations`: the inspector bare, or an arming by name whose answer flashes.
    pub(super) fn execute_automations(&mut self, args: &str) -> Vec<Action> {
        match parse_automations_command(args) {
            Ok(None) => self.open_automation_inspector(None),
            Ok(Some(request)) => self.request_automations(ReplyTo::Command, request),
            Err(message) => self.flash(message),
        }
        Vec::new()
    }

    /// Opens the inspector on the mirror, on `focus` when it names a script or a firing. Opening
    /// shows the failures the chip counted.
    pub(super) fn open_automation_inspector(&mut self, focus: Option<&str>) {
        if self.refuse_disabled(Feature::Automations) {
            return;
        }
        let Some(booted) = self.served_automations().map(Served::booted) else {
            self.flash(UNAVAILABLE_MSG.into());
            return;
        };
        self.automation.unseen_failures = 0;
        match booted {
            Some(state) => {
                for request in self.automation_inspector.open(state, focus) {
                    self.request_automations(ReplyTo::Inspector, request);
                }
            }
            None => self.automation_inspector.open_booting(focus),
        }
        let _ = self.refresh_automation_chip();
    }

    pub(super) fn handle_automation_action(&mut self, action: AutomationAction) {
        match action {
            AutomationAction::None | AutomationAction::Passthrough => {}
            AutomationAction::Close => self.automation_inspector.close(),
            AutomationAction::Request(request) => {
                self.request_automations(ReplyTo::Inspector, request);
            }
            AutomationAction::OpenScript { path, line } => {
                self.automation_inspector.close();
                let lines = line.map(|line| line as usize..=line as usize);
                self.open_workbench_file(&path, lines);
            }
            AutomationAction::Copy(text) => self.copy_to_clipboard(&text),
            AutomationAction::Cut { text, request } => {
                self.copy_labelled(&text, COPIED_SELECTION);
                if let Some(request) = request {
                    self.request_automations(ReplyTo::Inspector, request);
                }
            }
            AutomationAction::Flash(message) => self.flash(escape_terminal_controls(&message)),
            AutomationAction::OpenWorkflowRun(run_id) => {
                self.automation_inspector.close();
                self.open_workflow_inspector(Some(&run_id));
            }
        }
    }

    /// Brings the runtime up to date with what the event loop sees each tick: the facts its
    /// events carry, what the session waits on, and whether it settled. `blockers` is empty
    /// once the session has settled.
    pub(crate) fn observe_automations(
        &mut self,
        held_messages: bool,
        name: Option<String>,
        blockers: Vec<SettleBlocker>,
    ) {
        let Some(automations) = self.session_automations() else {
            return;
        };
        automations.observe(ObservedSession {
            facts: self.automation_facts(held_messages, name, 0),
            goal: self.state.goal.snapshot(),
            wait: self.input_wait(held_messages),
            blockers,
        });
    }

    /// What the open question form waits on, by its autopilot note.
    fn question_card_wait(&self) -> Option<InputKind> {
        self.question_form
            .is_open()
            .then(|| card_wait(self.question_form.autopilot_note(), InputKind::Question))
            .flatten()
    }

    /// The wait the runtime last heard of, when it is the open question form's own.
    pub(super) fn question_wait(&self) -> Option<InputWait> {
        let asked = self.question_card_wait()?;
        self.session_automations()?
            .input()
            .filter(|wait| wait.input == asked && wait.tool.is_none())
    }

    /// Someone at the terminal is working through the open question, so its `after` delays
    /// start over.
    pub(super) fn renew_question_wait(&self) {
        if let Some(wait) = self.question_wait() {
            self.signal_automations(needs_input(&wait));
        }
    }

    /// The user stopped the main run: every automation of the session holds until they type.
    pub(super) fn pause_automations(&self) {
        self.signal_automations(SessionSignal::Pause {
            by: PauseSource::User,
        });
    }

    /// A person sent a prompt: the runtime resets its unattended count and backoff and clears
    /// the pause latch.
    pub(super) fn human_input(&self) {
        self.signal_automations(SessionSignal::HumanInput);
    }

    pub(crate) fn sync_automation_profile(&self) {
        self.signal_automations(SessionSignal::ProfileAutomations(profile_armings(
            self.state.system_prompt_profile.as_deref(),
        )));
    }

    pub(super) fn automation_run_started(&mut self, started_by: StartedBy) {
        if let Some(automations) = self.session_automations() {
            automations.run_started(self.run_id, started_by, self.state.cost);
        }
    }

    pub(super) fn automation_injected(&mut self, origin: &AutomationEventOrigin) {
        if let Some(automations) = self.session_automations() {
            automations.injected(origin);
        }
    }

    /// A run took in a peer message, which may name who started the busy period. The work it
    /// assigns is the item the session holds: taking it in changes nothing the history's version
    /// would show.
    pub(super) fn automation_peer_injected(&mut self, origin: &PeerMessageOrigin) {
        let Some(automations) = self.session_automations() else {
            return;
        };
        automations.peer_injected(origin);
        if let Some(assignment) = &origin.assignment {
            self.automation.work.held = Some(HeldWork {
                group: assignment.group.clone(),
                work: assignment.work.clone(),
                attempt: assignment.attempt,
                max_attempts: assignment.max_attempts,
            });
        }
    }

    /// What became of the session's group work. The busy period records it, and `session.work`
    /// follows at once rather than once the history answers again, so the `idle` the period
    /// settles into already shows it.
    pub(crate) fn automation_work_reported(&mut self, reports: Vec<WorkReported>) {
        let Some(automations) = self.session_automations().cloned() else {
            return;
        };
        for report in reports {
            follow_report(&mut self.automation.work, &report);
            automations.work_reported(report);
        }
    }

    pub(super) fn automation_turn_complete(&mut self, message: &Message) {
        if let Some(automations) = self.session_automations() {
            automations.turn_complete(message);
        }
    }

    /// The agent pauses work a run took in and reported nothing for before the run ends, so the
    /// session holds none once it has.
    pub(super) fn automation_run_ended(&mut self, outcome: TurnOutcome, error: Option<String>) {
        let Some(automations) = self.session_automations().cloned() else {
            return;
        };
        self.automation.work.held = None;
        automations.run_ended(outcome, error, self.state.cost);
    }

    pub(super) fn automation_goal_finished(&self, result: &GoalResult, autopilot_owned: bool) {
        self.signal_automations(goal_finished(result, autopilot_owned));
    }

    /// A run that stopped on its goal, which stays active.
    pub(super) fn automation_goal_stalled(&self, autopilot_owned: bool) {
        if let Some(goal) = self.state.goal.snapshot() {
            self.signal_automations(goal_stalled(&goal, autopilot_owned));
        }
    }

    pub(super) fn automation_goal_cleared(
        &self,
        condition: &str,
        message: &str,
        autopilot_owned: bool,
    ) {
        if let Some(automations) = self.session_automations() {
            automations.goal_cleared(condition, message, autopilot_owned);
        }
    }

    /// Whether a `next` item could start a turn now as far as this session knows: it is idle
    /// with no modal up, a turn would be admitted, the runtime heard it settle, so a claim never
    /// joins the period that settle closes, and an item waits on nothing that still holds.
    /// Suppressed automatic wakes do not hold it: the runtime's own latch and limits do. A host's
    /// own client hears its session settle, so a remote tab leaves that to it.
    pub(crate) fn automation_delivery_due(&self) -> bool {
        let Some(served) = self.served_automations() else {
            return false;
        };
        self.status == Status::Idle
            && !self.has_modal_overlay()
            && self.check_run_admission().is_ok()
            && match served {
                Served::Local(automations) => automations.due(),
                Served::Remote(_) => true,
            }
    }
}

/// `/automations [arm NAME [{json}] | disarm NAME]`: `None` opens the inspector. The args are
/// the rest of the line after the name, so their JSON may hold spaces.
pub(super) fn parse_automations_command(args: &str) -> Result<Option<AutomationRequest>, String> {
    let args = args.trim();
    if args.is_empty() {
        return Ok(None);
    }
    let (word, rest) = split_word(args);
    let (name, rest) = split_word(rest.trim_start());
    let rest = rest.trim();
    match word.to_ascii_lowercase().as_str() {
        ARM_ARG if !name.is_empty() => {
            let args = (!rest.is_empty())
                .then(|| serde_json::from_str::<Value>(rest))
                .transpose()
                .map_err(|error| format!("{ARGS_NOT_JSON}{error}"))?;
            Ok(Some(AutomationRequest::Arm {
                name: name.to_owned(),
                args,
                origin: ArmOrigin::Manual,
            }))
        }
        DISARM_ARG if !name.is_empty() && rest.is_empty() => Ok(Some(AutomationRequest::Disarm {
            name: name.to_owned(),
        })),
        _ => Err(AUTOMATIONS_USAGE.to_owned()),
    }
}

fn split_word(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace).unwrap_or((text, ""))
}

/// `goal-chain failed at line 12 (/automations)`, without the line when the error has none.
fn failure_flash(firing: &FiringSummary) -> String {
    let name = escape_terminal_controls(&firing.automation);
    match firing.error.as_ref().and_then(|error| error.line) {
        Some(line) => format!("{name}{FAILED_AT_LINE}{line}{INSPECTOR_HINT}"),
        None => format!("{name}{FAILED}{INSPECTOR_HINT}"),
    }
}

/// `item` as `session.work` lists a paused item. An item in any other state, or paused for a
/// reason this build cannot name, is none.
fn paused_work(item: &AssignedWork) -> Option<PausedWork> {
    if item.state != WorkState::Paused.as_str() {
        return None;
    }
    let pause = WorkPause::from_text(item.reason.as_deref()?)?;
    Some(PausedWork {
        group: item.group.clone(),
        work: item.work.clone(),
        pause_reason: pause_reason(pause),
    })
}

/// What an open card of `kind` waits on, by its autopilot note.
fn card_wait(note: Option<&AutopilotNote>, kind: InputKind) -> Option<InputKind> {
    match note {
        Some(AutopilotNote::Deciding) => None,
        Some(AutopilotNote::Escalated { .. }) => Some(InputKind::Autopilot),
        None => Some(kind),
    }
}

/// Moves `work` by what became of one item: the session holds it no longer, and a pause its own
/// run made lists it first among the paused. A person pauses queued items of any member through
/// `/groups`, so whether such an item is this session's is the history's to say.
fn follow_report(work: &mut WorkView, report: &WorkReported) {
    let reported = |group: &str, name: &str| group == report.group && name == report.work;
    if work
        .held
        .as_ref()
        .is_some_and(|held| reported(&held.group, &held.work))
    {
        work.held = None;
    }
    work.paused
        .retain(|paused| !reported(&paused.group, &paused.work));
    if let Some(pause) = report
        .pause
        .clone()
        .filter(|pause| *pause != WorkPause::Manual)
    {
        work.paused.insert(
            0,
            PausedWork {
                group: report.group.clone(),
                work: report.work.clone(),
                pause_reason: pause_reason(pause),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::AgentEvent;
    use caudra_agent::peers::{COMPLETION_REQUIRED, PAUSED_BY_CANCEL};
    use caudra_automation::event::{
        Audience, IdleDetail, PauseReason, SenderKind, WorkOutcome, WorkReport,
    };
    use caudra_automation::meta::TriggerKind;
    use caudra_automation::snapshot::ErrorView;
    use caudra_providers::{PeerAssignment, PeerAudience};
    use caudra_storage::messages::PAUSED_BY_USER;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::app::tests::automation_runtime::LinkedAutomations;
    use crate::app::tests::{agent_msg, test_app};
    use crate::components::command::ParsedCommand;

    const MILLIS_PER_SECOND: i64 = 1_000;
    const NOW: i64 = 1_790_000_000_000;
    const LATER: i64 = NOW + MILLIS_PER_SECOND;
    const AUTOMATION: &str = "courier";
    const OTHER_AUTOMATION: &str = "watchdog";
    const FIRE_ID: &str = "fire-1";
    const LINE: u32 = 12;
    const ERROR_KIND: &str = "runtime";
    const ERROR_MESSAGE: &str = "boom";
    const AUTOMATIONS_COMMAND: &str = "/automations";
    const ARGS: &str = r#"{"every":5}"#;
    const ARGS_WITH_SPACES: &str = r#"{ "repo": "my project", "every": 5 }"#;
    const BAD_JSON: &str = "{repo: mine}";
    const UNKNOWN_SUBCOMMAND: &str = "trust";
    const NOT_SETTLED: &str = "the settle after a run must report the period it closes";
    const SENDS_NOTHING: &str = "a malformed command must send no request";
    const SINCE: i64 = NOW / MILLIS_PER_SECOND;
    /// The run `agent_msg` events belong to.
    const RUN_ID: u64 = 1;
    const GROUP: &str = "ci-triage";
    const OTHER_GROUP: &str = "release";
    const WORK: &str = "quiet-amber-fox";
    const PAUSED: &str = "steady-teal-wren";
    const QUEUED: &str = "bright-cold-moth";
    const ATTEMPT: u32 = 2;
    const MAX_ATTEMPTS: u32 = 3;
    const MESSAGE_ID: &str = "brisk-calm-otter";
    const SENDER_NAME: &str = "Reviewer";
    const SENDER: &str = "@reviewer";
    const PUBLISHER: &str = "Publisher";
    const TOPIC: &str = "ci.failures";
    const PEER_TEXT: &str = "the linker step is flaky again";
    const UNKNOWN_REASON: &str = "paused by a later build";

    /// The busy period the automations' tally closes at `LATER`.
    fn settled(app: &App) -> Option<IdleDetail> {
        app.session_automations()?
            .signals(|signals| signals.busy.settle(LATER))
    }

    fn held_item(work: &str) -> HeldWork {
        HeldWork {
            group: GROUP.into(),
            work: work.into(),
            attempt: ATTEMPT,
            max_attempts: MAX_ATTEMPTS,
        }
    }

    fn paused_item(work: &str, pause_reason: PauseReason) -> PausedWork {
        PausedWork {
            group: GROUP.into(),
            work: work.into(),
            pause_reason,
        }
    }

    /// `work` as the history answers it for the session holding or pausing it.
    fn assigned_item(work: &str, state: WorkState, reason: Option<&str>) -> AssignedWork {
        AssignedWork {
            work: work.into(),
            group: GROUP.into(),
            state: state.as_str().into(),
            attempt: ATTEMPT,
            max_attempts: MAX_ATTEMPTS,
            topic: Some(TOPIC.into()),
            publisher: PUBLISHER.into(),
            reason: reason.map(str::to_owned),
            result: None,
        }
    }

    fn outcome(work: &str, outcome: WorkOutcome, pause: Option<WorkPause>) -> WorkReported {
        WorkReported {
            group: GROUP.into(),
            work: work.into(),
            outcome,
            pause,
            detail: None,
        }
    }

    /// A direct message from a session.
    fn peer_message() -> PeerMessageOrigin {
        PeerMessageOrigin {
            screening: None,
            message_id: MESSAGE_ID.into(),
            delivery: None,
            audience: PeerAudience::Direct,
            sender_name: SENDER_NAME.into(),
            sender_handle: None,
            reply_target: SENDER.into(),
            reply_to: None,
            external: false,
            ingress: false,
            automation: None,
            assignment: None,
            commission: None,
            sender_machine: None,
            thread: None,
        }
    }

    /// The topic message that assigns `WORK`.
    fn assignment() -> PeerMessageOrigin {
        PeerMessageOrigin {
            audience: PeerAudience::Topic {
                topic: TOPIC.into(),
            },
            assignment: Some(Box::new(PeerAssignment {
                group: GROUP.into(),
                work: WORK.into(),
                attempt: ATTEMPT,
                max_attempts: MAX_ATTEMPTS,
            })),
            ..peer_message()
        }
    }

    fn started_by_peer() -> StartedBy {
        StartedBy::Peer {
            message_id: MESSAGE_ID.into(),
            sender: Some(SENDER.into()),
            sender_kind: SenderKind::Session,
            audience: Audience::Direct,
            topic: None,
        }
    }

    fn started_by_work() -> StartedBy {
        StartedBy::Work {
            group: GROUP.into(),
            work: WORK.into(),
            attempt: ATTEMPT,
            max_attempts: MAX_ATTEMPTS,
            message_id: MESSAGE_ID.into(),
            topic: Some(TOPIC.into()),
        }
    }

    /// A session that holds `WORK` and paused `PAUSED` when a person stopped its run.
    fn holding_work() -> WorkView {
        WorkView {
            held: Some(held_item(WORK)),
            paused: vec![paused_item(PAUSED, PauseReason::Cancelled)],
        }
    }

    fn arm(args: Option<Value>) -> AutomationRequest {
        AutomationRequest::Arm {
            name: AUTOMATION.into(),
            args,
            origin: ArmOrigin::Manual,
        }
    }

    fn failed_firing(line: Option<u32>) -> FiringSummary {
        FiringSummary {
            fire_id: FIRE_ID.into(),
            automation: AUTOMATION.into(),
            digest: String::new(),
            trigger: TriggerKind::Armed,
            trigger_index: 0,
            event_key: None,
            consumed: false,
            status: FiringStatus::Failed,
            reason: None,
            error: Some(ErrorView {
                kind: ERROR_KIND.into(),
                message: ERROR_MESSAGE.into(),
                line,
                column: None,
            }),
            repeats: 1,
            attempts: 0,
            polls: 0,
            state_outcome: None,
            queued_at: NOW,
            deferred_until: None,
            started_at: None,
            finished_at: None,
            action_count: 0,
            first_action: None,
        }
    }

    #[test_case("", None ; "bare")]
    #[test_case(&format!("{ARM_ARG} {AUTOMATION}"), Some(arm(None)) ; "arm_without_args")]
    #[test_case(&format!("{ARM_ARG} {AUTOMATION} {ARGS}"), Some(arm(Some(json!({ "every": 5 })))) ; "arm_with_json")]
    #[test_case(
        &format!(" {ARM_ARG}  {AUTOMATION}  {ARGS_WITH_SPACES} "),
        Some(arm(Some(json!({ "repo": "my project", "every": 5 }))));
        "json_with_spaces"
    )]
    #[test_case(
        &format!("{DISARM_ARG} {AUTOMATION}"),
        Some(AutomationRequest::Disarm { name: AUTOMATION.into() });
        "disarm"
    )]
    fn the_command_reads_as_the_request_it_sends(line: &str, expected: Option<AutomationRequest>) {
        assert_eq!(parse_automations_command(line), Ok(expected));
    }

    #[test_case(&format!("{ARM_ARG} {AUTOMATION} {BAD_JSON}"), ARGS_NOT_JSON ; "bad_json")]
    #[test_case(&format!("{UNKNOWN_SUBCOMMAND} {AUTOMATION}"), AUTOMATIONS_USAGE ; "unknown_subcommand")]
    #[test_case(ARM_ARG, AUTOMATIONS_USAGE ; "arm_without_a_name")]
    #[test_case(&format!("{DISARM_ARG} {AUTOMATION} {ARGS}"), AUTOMATIONS_USAGE ; "disarm_with_args")]
    fn a_malformed_command_sends_nothing_and_says_why(line: &str, message: &str) {
        let error = parse_automations_command(line).expect_err(SENDS_NOTHING);
        assert!(error.starts_with(message), "{error}");
    }

    /// Without a runtime a well-formed command says so, so a parse error flashing instead
    /// shows nothing was sent.
    #[test_case("", UNAVAILABLE_MSG ; "bare")]
    #[test_case(&format!("{DISARM_ARG} {AUTOMATION}"), UNAVAILABLE_MSG ; "disarm")]
    #[test_case(&format!("{ARM_ARG} {AUTOMATION} {BAD_JSON}"), ARGS_NOT_JSON ; "bad_json")]
    fn without_a_runtime_the_command_says_why_it_did_nothing(args: &str, message: &str) {
        let mut app = test_app();

        let actions = app.execute_command(
            ParsedCommand {
                name: AUTOMATIONS_COMMAND.into(),
                args: args.into(),
            },
            0,
        );

        assert!(actions.is_empty());
        let flash = app.status_bar.flash_text().unwrap_or_default();
        assert!(flash.starts_with(message), "{flash}");
        assert!(!app.automation_inspector.is_open());
    }

    #[test]
    fn a_failure_flashes_at_most_once_a_minute_per_automation() {
        let mut link = AutomationLink::default();
        let first = Instant::now();
        let within = first + FAILURE_FLASH_INTERVAL / 2;

        assert!(link.failure_flash_due(AUTOMATION, first));
        assert!(!link.failure_flash_due(AUTOMATION, within));
        assert!(link.failure_flash_due(OTHER_AUTOMATION, within));
        assert!(link.failure_flash_due(AUTOMATION, first + FAILURE_FLASH_INTERVAL));
    }

    #[test_case(Some(LINE), &format!("{AUTOMATION}{FAILED_AT_LINE}{LINE}{INSPECTOR_HINT}") ; "at_its_line")]
    #[test_case(None, &format!("{AUTOMATION}{FAILED}{INSPECTOR_HINT}") ; "without_a_line")]
    fn a_failure_flash_names_the_automation_and_where_it_failed(line: Option<u32>, expected: &str) {
        assert_eq!(failure_flash(&failed_firing(line)), expected);
    }

    /// The loop polls replies on the pending frame while a task still holds a sender.
    #[test]
    fn a_request_in_flight_keeps_the_loop_looking_for_its_answer() {
        let app = test_app();
        assert_eq!(app.automation_cadence(), Cadence::IDLE);

        let in_flight = app.automation.replies.tx.clone();
        assert_eq!(app.automation_cadence(), Cadence::PENDING);

        drop(in_flight);
        assert_eq!(app.automation_cadence(), Cadence::IDLE);
    }

    #[test]
    fn the_facts_show_the_groups_and_the_work_the_session_holds_and_paused() {
        let mut app = test_app();
        app.automation.work.held = Some(held_item(WORK));

        app.set_automation_groups(vec![GROUP.into(), OTHER_GROUP.into()]);
        app.set_automation_paused_work(&[
            assigned_item(WORK, WorkState::Leased, None),
            assigned_item(PAUSED, WorkState::Paused, Some(PAUSED_BY_CANCEL)),
            assigned_item(QUEUED, WorkState::Paused, Some(PAUSED_BY_USER)),
        ]);

        let facts = app.automation_facts(false, None, SINCE);
        assert_eq!(facts.groups, [GROUP, OTHER_GROUP]);
        assert_eq!(
            facts.work,
            WorkView {
                held: Some(held_item(WORK)),
                paused: vec![
                    paused_item(PAUSED, PauseReason::Cancelled),
                    paused_item(QUEUED, PauseReason::Manual),
                ],
            }
        );
    }

    #[test_case(WorkState::Paused, Some(COMPLETION_REQUIRED), Some(PauseReason::CompletionRequired) ; "paused_by_its_run")]
    #[test_case(WorkState::Paused, Some(PAUSED_BY_USER), Some(PauseReason::Manual) ; "paused_by_a_person")]
    #[test_case(WorkState::Paused, Some(UNKNOWN_REASON), None ; "paused_for_a_reason_without_a_name")]
    #[test_case(WorkState::Pausing, Some(PAUSED_BY_CANCEL), None ; "still_pausing")]
    fn only_a_paused_item_with_a_named_reason_is_listed_as_paused(
        state: WorkState,
        reason: Option<&str>,
        expected: Option<PauseReason>,
    ) {
        assert_eq!(
            paused_work(&assigned_item(WORK, state, reason)),
            expected.map(|reason| paused_item(WORK, reason))
        );
    }

    #[test_case(
        outcome(WORK, WorkOutcome::Completed, None),
        None,
        &[(PAUSED, PauseReason::Cancelled)];
        "the_held_item_completes"
    )]
    #[test_case(
        outcome(WORK, WorkOutcome::Paused, Some(WorkPause::TurnLimit)),
        None,
        &[(WORK, PauseReason::TurnLimit), (PAUSED, PauseReason::Cancelled)];
        "the_held_item_pauses"
    )]
    #[test_case(outcome(PAUSED, WorkOutcome::Failed, None), Some(WORK), &[] ; "a_paused_item_fails")]
    #[test_case(
        outcome(QUEUED, WorkOutcome::Paused, Some(WorkPause::Manual)),
        Some(WORK),
        &[(PAUSED, PauseReason::Cancelled)];
        "a_person_pauses_a_queued_item"
    )]
    fn a_report_moves_the_work_the_facts_show(
        report: WorkReported,
        held: Option<&str>,
        paused: &[(&str, PauseReason)],
    ) {
        let mut work = holding_work();

        follow_report(&mut work, &report);

        assert_eq!(work.held, held.map(held_item));
        assert_eq!(
            work.paused,
            paused
                .iter()
                .map(|&(name, reason)| paused_item(name, reason))
                .collect::<Vec<_>>()
        );
    }

    #[test_case(peer_message(), started_by_peer(), None ; "a_peer_message")]
    #[test_case(assignment(), started_by_work(), Some(WORK) ; "a_work_assignment")]
    fn the_peer_message_a_mailbox_run_took_in_names_who_started_its_period(
        origin: PeerMessageOrigin,
        expected: StartedBy,
        held: Option<&str>,
    ) {
        let mut app = test_app();
        let linked = LinkedAutomations::courier(&mut app);
        app.status = Status::Streaming;
        app.run_id = RUN_ID;
        app.automation_run_started(StartedBy::Mailbox);

        app.update(agent_msg(AgentEvent::Injected {
            text: PEER_TEXT.into(),
            task_event: None,
            peer_event: Some(origin),
            automation_event: None,
            autopilot_event: None,
        }));

        assert_eq!(
            app.automation_facts(false, None, SINCE).work.held,
            held.map(held_item)
        );
        let Some(idle) = settled(&app) else {
            panic!("{NOT_SETTLED}");
        };
        assert_eq!(idle.started_by, expected);
        linked.stop();
    }

    #[test]
    fn a_reported_outcome_reaches_the_period_and_the_facts_at_once() {
        let mut app = test_app();
        let linked = LinkedAutomations::courier(&mut app);
        app.automation_run_started(StartedBy::Mailbox);
        app.automation_peer_injected(&assignment());
        let paused = outcome(WORK, WorkOutcome::Paused, Some(WorkPause::TurnLimit));

        app.automation_work_reported(vec![paused.clone(), paused]);

        assert_eq!(
            app.automation_facts(false, None, SINCE).work,
            WorkView {
                held: None,
                paused: vec![paused_item(WORK, PauseReason::TurnLimit)],
            }
        );
        let Some(idle) = settled(&app) else {
            panic!("{NOT_SETTLED}");
        };
        assert_eq!(
            idle.work,
            [WorkReport {
                group: GROUP.into(),
                work: WORK.into(),
                outcome: WorkOutcome::Paused,
                pause_reason: Some(PauseReason::TurnLimit),
                detail: None,
            }]
        );
        linked.stop();
    }
}
