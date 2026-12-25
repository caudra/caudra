//! A session reopened after Caudra stopped in the middle of work: what the previous process left
//! unfinished, what each call that never settled says now, and the one-shot reminder a resumed
//! agent reads before it carries on. A turn that a paused space or a spent budget ended goes on
//! by the same reminder.

use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use caudra_config::ResumeInterrupted;
use caudra_config::limits::Refusal;
use caudra_providers::{
    AgentError, ContentBlock, HistoryItem, HistoryItemKind, Message, Role, expand_message,
};
use caudra_storage::background::{JobKind, JobOwner};
use caudra_storage::sessions::StoredOpenRun;
use caudra_storage::shell_history::ShellExecutionRecord;
use event_listener::Event;
use flume::{Receiver, Sender, TrySendError};
use serde::Serialize;
use serde_json::Value;
use tracing::warn;

use crate::DoneReason;
use crate::background::BROWSER_WAIT_INTERRUPTED;
use crate::code::resume::{self, CodeResume};

pub const NUDGE_OPEN: &str = "<system-reminder>\n# Resumed after interruption";
const HEADING_DETAIL_SEPARATOR: &str = ": ";
const NUDGE_CLOSE: &str = "</system-reminder>";
const RECONCILE: &str = "Before you continue, reconcile: check what the interrupted work changed (files, git status, processes that may still run detached), and rerun only what is safe to repeat. Then carry on with the task.";
const CRASHED: &str = "Caudra stopped unexpectedly (a crash or a kill)";
const SHUT_DOWN: &str = "Caudra was shut down";
const WHILE_WORKING: &str = "while you were working";
const WHILE_WAITING: &str = "while you were waiting on background work";
const REOPENED: &str = "The session has been reopened.";
const LIMIT_STOPPED: &str = "This turn stopped because of a limit";
const LIMIT_LIFTED: &str = "The limit no longer holds.";
const GOES_ON_RESUMED: &str = "This turn goes on when the space is resumed.";
const GOES_ON_RAISED: &str = "This turn goes on then, or as soon as the budget is raised.";
const INTERRUPTED_HEADING: &str = "Interrupted:";
const LINE_MARK: &str = "- ";
pub const CALL_INTERRUPTED: &str = "Interrupted: Caudra stopped while this call ran. Its effects are unknown and it was not run again.";
pub const CODE_RESUMES: &str = "Interrupted: Caudra stopped while this `code` run ran. It resumes from its journal and skips the calls it already finished. Its result arrives as a report.";
const TASK_TOOL: &str = "task";
const MAIN_TURN: &str = "main turn";
const MAIN_CHAT: &str = "main chat";
const BACKGROUND_WORK: &str = "background work";
const ONE_TASK: &str = "1 task";
const SECS_PER_HOUR: u64 = 3600;
pub const NOTHING_AWAITS_RESUME: &str = "nothing the session found cut off waits on a resume";

/// Why the previous process left work unfinished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCause {
    Crash,
    Shutdown,
}

/// What the main chat was doing when Caudra stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainState {
    /// A turn was running.
    Working,
    /// The turn had ended, but work it started was still going.
    AwaitingBackground,
    Idle,
}

/// One job the previous process left unfinished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptedJob {
    pub task_id: String,
    pub invocation_id: String,
    /// The call that launched it, which for a foreground task is the call its caller still waits on.
    pub call_id: String,
    pub kind: JobKind,
    pub owner: JobOwner,
    pub background: bool,
    pub label: String,
    pub cause: StopCause,
    /// Restarts its run was already resumed across.
    pub restarts: u32,
    /// Unix seconds of its last saved progress.
    pub stopped_at: u64,
}

/// Everything a reopened session's background runtime found cut off.
#[derive(Debug, Clone, Default)]
pub struct RestoredWork {
    pub jobs: Vec<InterruptedJob>,
    /// Commands that were running in a shell call when the process went away.
    pub shells: Vec<ShellExecutionRecord>,
    /// The saved transcript of each interrupted agent task, by task_id, with
    /// its open calls answered.
    pub transcripts: HashMap<String, Arc<Vec<Message>>>,
    /// The calls each of those transcripts left open, by task_id.
    pub dangling: HashMap<String, Vec<DanglingCall>>,
    /// Tasks whose finished result an earlier build lost to a failed save,
    /// recovered on this load, by task_id.
    pub recovered: Vec<String>,
    /// The `code` runs a call of the main transcript may have left running.
    pub code_runs: Vec<InterruptedCodeRun>,
    /// Reports resumed `code` runs owe the main chat, which an earlier process never delivered.
    pub code_reports: Vec<OwedCodeReport>,
}

/// A report a resumed `code` run owes its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedCodeReport {
    pub run_id: String,
    pub report: String,
}

/// A `code` run the previous process left running, by the call it served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptedCodeRun {
    pub call_id: String,
    pub run_id: String,
    /// Why it cannot resume from its journal. A refused run is already finished.
    pub refused: Option<String>,
    /// When its `timeoutSec` ends it, as its journal recorded.
    pub deadline: Option<RunDeadline>,
}

/// When the `timeoutSec` of a `code` run ends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDeadline {
    pub timeout: Duration,
    pub at: SystemTime,
}

impl RunDeadline {
    /// The time left before the deadline, zero once it has passed.
    pub fn remaining(&self) -> Duration {
        self.at
            .duration_since(SystemTime::now())
            .unwrap_or_default()
    }
}

impl RestoredWork {
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty() && self.shells.is_empty()
    }

    /// The agent tasks the main chat started, which a resume restarts.
    pub fn resumable(&self) -> impl Iterator<Item = &InterruptedJob> {
        self.owned_by(&JobOwner::Main)
            .filter(|job| job.kind == JobKind::Agent)
    }

    pub fn owned_by<'a>(&'a self, owner: &'a JobOwner) -> impl Iterator<Item = &'a InterruptedJob> {
        self.jobs.iter().filter(move |job| &job.owner == owner)
    }

    /// Shutdown only when every job says so: one a crash cut off means the
    /// process never finished stopping.
    pub fn cause(&self) -> StopCause {
        match self.jobs.iter().all(|job| job.cause == StopCause::Shutdown) && !self.jobs.is_empty()
        {
            true => StopCause::Shutdown,
            false => StopCause::Crash,
        }
    }

    fn shell(&self, call_id: &str) -> Option<&ShellExecutionRecord> {
        self.shells.iter().find(|shell| shell.call_id == call_id)
    }

    fn agent_task(&self, call_id: &str) -> Option<&InterruptedJob> {
        self.jobs
            .iter()
            .find(|job| job.kind == JobKind::Agent && job.call_id == call_id)
    }

    pub fn code_run(&self, call_id: &str) -> Option<&InterruptedCodeRun> {
        self.code_runs.iter().find(|run| run.call_id == call_id)
    }
}

/// What a reopened session's background runtime found cut off, and the calls
/// its transcript left open.
pub type CutOff = (RestoredWork, Vec<DanglingCall>);

/// The [`CutOff`] of a reopened session, for the one reader that takes it, the main chat's
/// reminder, held for the session's next run, and what the session's tabs show of what was cut
/// off.
#[derive(Clone, Default)]
pub struct RestoredInterruption(Arc<Shared>);

#[derive(Default)]
struct Shared {
    restored: Mutex<Restored>,
    /// Notified each time a reminder is held or a tab asks the session to resume.
    changed: Event,
}

#[derive(Default)]
struct Restored {
    cut_off: Option<CutOff>,
    reminder: Option<HeldResume>,
    /// Whether the session starts the run that resumes what was cut off on its own.
    resumes: bool,
    reopened: Option<ReopenedWork>,
    /// Where the host's resume stands, on a copy of a session another host runs.
    heard: ResumeOffer,
    /// Who hears the offer move.
    watchers: Vec<Sender<()>>,
}

impl Restored {
    fn offer_moved(&mut self) {
        self.watchers
            .retain(|watcher| !matches!(watcher.try_send(()), Err(TrySendError::Disconnected(()))));
    }
}

/// What a session's reopening found cut off, and where its resume stands.
struct ReopenedWork {
    interruption: Arc<Interruption>,
    resume: ResumeState,
}

enum ResumeState {
    Settled(Reopened),
    /// Waits on a tab's `/continue`.
    Awaiting,
    /// A tab asked the session to resume it.
    Requested,
    /// A tab resumed it, or the session did for one.
    Claimed,
    /// A run started before anything resumed it.
    Superseded,
}

/// Where the resume a tab offers stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResumeOffer {
    #[default]
    Open,
    /// Another tab resumed the work, or asked the session to.
    Resumed,
    /// A run started before anything resumed it.
    Superseded,
}

/// What a tab does with what its session's reopening found cut off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reopened {
    /// Nothing resumes it, so the tab says what was cut off.
    Told,
    /// A tab's `/continue` resumes it.
    Awaiting,
    /// The session resumes it. `at_once` when the run that resumes it starts with the reminder,
    /// whose row says what resumed.
    Resuming { at_once: bool },
}

/// Where a reopened session's resume stands, as a tab joining it shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReopenedView {
    pub summary: String,
    /// `None` once a tab resumed it.
    pub reopened: Option<Reopened>,
    /// Whether the run that resumes it starts with the reminder.
    pub at_once: bool,
    /// The agent tasks whose saved transcripts show as chats of their own.
    pub chats: Vec<InterruptedJob>,
}

/// What restarts each piece of cut-off work a resume picks back up.
pub trait Resumer {
    fn resume_task(&mut self, job: &InterruptedJob, prompt: String);
    fn resume_code(&mut self, code_resume: CodeResume);
}

/// The main chat's reminder after a restart or a limit, held for its next run.
pub(crate) struct HeldResume {
    pub(crate) nudge: Message,
    /// Whether the session starts that run on its own.
    pub(crate) starts: bool,
    /// Whether that run picks the cut-off turn back up.
    pub(crate) resume: bool,
    /// Whether a limit ended that turn. It then goes on beside work that still runs.
    pub(crate) limited: bool,
}

impl RestoredInterruption {
    pub fn new(work: RestoredWork, dangling: Vec<DanglingCall>) -> Self {
        Self(Arc::new(Shared {
            restored: Mutex::new(Restored {
                cut_off: Some((work, dangling)),
                ..Restored::default()
            }),
            changed: Event::new(),
        }))
    }

    fn restored(&self) -> MutexGuard<'_, Restored> {
        self.0
            .restored
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The work and the open calls for the first caller, `None` for every later one.
    pub fn take(&self) -> Option<CutOff> {
        self.restored().cut_off.take()
    }

    /// Reads the work and the open calls nobody took yet, without taking them.
    pub fn read<T>(&self, read: impl FnOnce(Option<&CutOff>) -> T) -> T {
        read(self.restored().cut_off.as_ref())
    }

    pub(crate) fn hold(&self, reminder: Option<HeldResume>) {
        {
            let mut restored = self.restored();
            restored.resumes = reminder.as_ref().is_some_and(|held| held.starts);
            restored.reminder = reminder;
        }
        self.0.changed.notify(usize::MAX);
    }

    /// Holds the turn `refusal` ended until the limit lets it go on. A reminder no run read yet
    /// stays the one it reads.
    pub fn hold_turn(&self, refusal: &Refusal) {
        let mut held = held_turn(refusal);
        if let Some((unread, _)) = self.take_reminder() {
            held.nudge = unread;
        }
        self.hold(Some(held));
    }

    /// Resolves once the session owes a run of its own that resumes what was cut off. A resume a
    /// tab asked for meanwhile restarts the work through what `resumer` builds as it restarts.
    pub(crate) async fn owed<R: Resumer>(&self, resumer: impl Fn() -> Option<R>) {
        loop {
            let changed = self.0.changed.listen();
            self.resume_requested(&resumer);
            if self.resume_owed() {
                return;
            }
            changed.await;
        }
    }

    fn resume_requested<R: Resumer>(&self, resumer: &impl Fn() -> Option<R>) {
        let interruption = {
            let mut restored = self.restored();
            let Some(reopened) = restored
                .reopened
                .as_mut()
                .filter(|reopened| matches!(reopened.resume, ResumeState::Requested))
            else {
                return;
            };
            reopened.resume = ResumeState::Claimed;
            Arc::clone(&reopened.interruption)
        };
        match resumer() {
            Some(mut resumer) => interruption.resume_work(&mut resumer),
            None => warn!("interrupted work not resumed: background tasks are unavailable"),
        }
        self.hold(interruption.main_resume());
    }

    /// Records what the reopening found cut off and how the session takes it.
    pub fn reopen(&self, reopened: Reopened, interruption: Interruption) {
        let resume = match reopened {
            Reopened::Awaiting => ResumeState::Awaiting,
            settled => ResumeState::Settled(settled),
        };
        self.restored().reopened = Some(ReopenedWork {
            interruption: Arc::new(interruption),
            resume,
        });
    }

    /// Claims the resume for a tab that resumes what was cut off itself: `false` once another
    /// tab resumed it.
    pub fn claim_resume(&self) -> bool {
        let mut restored = self.restored();
        let Some(reopened) = &mut restored.reopened else {
            return true;
        };
        match reopened.resume {
            ResumeState::Requested | ResumeState::Claimed | ResumeState::Superseded => false,
            ResumeState::Settled(_) | ResumeState::Awaiting => {
                reopened.resume = ResumeState::Claimed;
                restored.offer_moved();
                true
            }
        }
    }

    /// Where the resume a tab offers stands.
    pub fn resume_offer(&self) -> ResumeOffer {
        let restored = self.restored();
        match restored.reopened.as_ref().map(|reopened| &reopened.resume) {
            Some(ResumeState::Requested | ResumeState::Claimed) => ResumeOffer::Resumed,
            Some(ResumeState::Superseded) => ResumeOffer::Superseded,
            Some(ResumeState::Settled(_) | ResumeState::Awaiting) => ResumeOffer::Open,
            None => restored.heard,
        }
    }

    /// Wakes each time the offer moves, for a reader that cannot read it in place.
    pub fn watch(&self) -> Receiver<()> {
        let (moved, moves) = flume::bounded(1);
        self.restored().watchers.push(moved);
        moves
    }

    /// Takes where the host's resume stands, on a copy of a session another host runs.
    pub(crate) fn hear(&self, offer: ResumeOffer) {
        let mut restored = self.restored();
        restored.heard = offer;
        restored.offer_moved();
    }

    /// Ends the resume a tab's `/continue` offers as a run starts.
    pub fn supersede(&self) {
        let mut restored = self.restored();
        if let Some(reopened) = restored
            .reopened
            .as_mut()
            .filter(|reopened| matches!(reopened.resume, ResumeState::Awaiting))
        {
            reopened.resume = ResumeState::Superseded;
            restored.offer_moved();
        }
    }

    /// Has the session resume what waits on a tab's `/continue`, for a tab that resumes nothing
    /// itself: the tasks and `code` runs restart, then the session starts the main chat's run.
    /// Once another tab resumed it there is nothing left to do.
    pub fn resume(&self) -> Result<(), String> {
        {
            let mut restored = self.restored();
            let Some(reopened) = &mut restored.reopened else {
                return Err(NOTHING_AWAITS_RESUME.into());
            };
            match reopened.resume {
                ResumeState::Awaiting => {
                    reopened.resume = ResumeState::Requested;
                    restored.offer_moved();
                }
                ResumeState::Requested | ResumeState::Claimed => return Ok(()),
                ResumeState::Settled(_) | ResumeState::Superseded => {
                    return Err(NOTHING_AWAITS_RESUME.into());
                }
            }
        }
        self.0.changed.notify(usize::MAX);
        Ok(())
    }

    /// What a tab joining the session shows of what its reopening found cut off.
    pub fn view(&self) -> Option<ReopenedView> {
        let restored = self.restored();
        let ReopenedWork {
            interruption,
            resume,
        } = restored.reopened.as_ref()?;
        Some(ReopenedView {
            summary: interruption.summary(),
            reopened: match resume {
                ResumeState::Settled(reopened) => Some(*reopened),
                ResumeState::Awaiting => Some(Reopened::Awaiting),
                ResumeState::Requested | ResumeState::Claimed | ResumeState::Superseded => None,
            },
            at_once: interruption.resumes_at_once(),
            chats: interruption
                .work
                .jobs
                .iter()
                .filter(|job| interruption.work.transcripts.contains_key(&job.task_id))
                .cloned()
                .collect(),
        })
    }

    /// The saved transcript of the interrupted task, as its chat shows it.
    pub fn transcript(&self, task_id: &str) -> Option<Arc<Vec<Message>>> {
        self.restored()
            .reopened
            .as_ref()?
            .interruption
            .work
            .transcripts
            .get(task_id)
            .cloned()
    }

    /// Whether the session resumes what was cut off on its own, as it decided on reopening, also
    /// once the run that resumes it took the reminder.
    pub fn session_resumes(&self) -> bool {
        self.restored().resumes
    }

    /// Whether the session owes a run of its own that resumes what was cut off.
    pub fn resume_owed(&self) -> bool {
        self.restored()
            .reminder
            .as_ref()
            .is_some_and(|held| held.starts)
    }

    /// Whether what it owes is a turn a limit ended.
    pub(crate) fn limited(&self) -> bool {
        self.restored()
            .reminder
            .as_ref()
            .is_some_and(|held| held.limited)
    }

    /// The reminder the starting run reads, and whether it picks the cut-off turn back up.
    pub(crate) fn take_reminder(&self) -> Option<(Message, bool)> {
        self.restored()
            .reminder
            .take()
            .map(|held| (held.nudge, held.resume))
    }

    /// For a front end that resumes what was cut off itself: the next run reads `nudge` in place
    /// of the session's reminder, and the session resumes nothing on its own.
    pub fn hand_over(&self, nudge: Option<Message>) {
        self.hold(nudge.map(|nudge| HeldResume {
            nudge,
            starts: false,
            resume: false,
            limited: false,
        }));
    }
}

/// What a reopened session found cut off, and what its main chat was doing
/// when Caudra stopped.
#[derive(Debug, Clone)]
pub struct Interruption {
    pub work: RestoredWork,
    /// The calls the main transcript left open, answered on restore.
    pub dangling: Vec<DanglingCall>,
    pub main: MainState,
    pub cause: StopCause,
    /// Unix seconds of the last progress the interrupted work saved.
    pub stopped_at: u64,
    /// Automatic resumes this work already died in.
    pub attempts: u32,
}

impl Interruption {
    /// `None` when nothing was cut off. `last_saved` is when the session was
    /// last written, in Unix seconds.
    pub fn new(
        work: RestoredWork,
        dangling: Vec<DanglingCall>,
        open_run: Option<&StoredOpenRun>,
        last_saved: u64,
    ) -> Option<Self> {
        let main = main_state(open_run.is_some() || !dangling.is_empty(), &work);
        if main == MainState::Idle && work.is_empty() {
            return None;
        }
        let cause = match open_run {
            Some(run) if run.shut_down_at.is_some() => StopCause::Shutdown,
            Some(_) => StopCause::Crash,
            None => work.cause(),
        };
        let stopped_at = work
            .jobs
            .iter()
            .map(|job| job.stopped_at)
            .chain((main == MainState::Working).then_some(last_saved))
            .max()
            .unwrap_or(last_saved);
        let attempts = work
            .resumable()
            .map(|job| job.restarts)
            .chain(open_run.map(|run| run.resume_attempts))
            .max()
            .unwrap_or_default();
        Some(Self {
            work,
            dangling,
            main,
            cause,
            stopped_at,
            attempts,
        })
    }

    /// What `configured` comes to for this work: `auto` asks instead once a
    /// resume already crashed in it, once it is older than `max_age_hours`, or
    /// while automatic wakes are held.
    pub fn choice(
        &self,
        configured: ResumeInterrupted,
        max_age_hours: u64,
        now: u64,
        wakes_suppressed: bool,
    ) -> ResumeInterrupted {
        let stale =
            now.saturating_sub(self.stopped_at) > max_age_hours.saturating_mul(SECS_PER_HOUR);
        let crash_loop = self.attempts > 0 && self.cause == StopCause::Crash;
        match configured {
            ResumeInterrupted::Auto if crash_loop || stale || wakes_suppressed => {
                ResumeInterrupted::Ask
            }
            configured => configured,
        }
    }

    /// Whether a resume has anything to restart.
    pub fn resumable(&self) -> bool {
        self.main == MainState::Working || self.work.resumable().next().is_some()
    }

    /// What a tab does with this work under `choice`.
    pub fn reopened(&self, choice: ResumeInterrupted) -> Reopened {
        let wakes_main = self.main == MainState::AwaitingBackground;
        if choice == ResumeInterrupted::Off || !(self.resumable() || wakes_main) {
            return Reopened::Told;
        }
        if choice == ResumeInterrupted::Ask {
            return Reopened::Awaiting;
        }
        Reopened::Resuming {
            at_once: self.resumes_at_once(),
        }
    }

    /// Whether the run that resumes this work starts with the reminder: a cut-off turn, or a
    /// main chat that waited on work none of which restarts.
    pub fn resumes_at_once(&self) -> bool {
        match self.main {
            MainState::Working => true,
            MainState::AwaitingBackground => self.work.resumable().next().is_none(),
            MainState::Idle => false,
        }
    }

    /// Restarts the tasks the main chat started, then the `code` runs its open calls left
    /// running.
    pub fn resume_work(&self, resumer: &mut (impl Resumer + ?Sized)) {
        for job in self.work.resumable() {
            resumer.resume_task(job, self.task_nudge(job));
        }
        let (code_resumes, _) = resume::plan(&self.work, &self.dangling);
        for code_resume in code_resumes {
            resumer.resume_code(code_resume);
        }
    }

    /// The main chat's reminder once its work restarted, which a run the session starts reads,
    /// unless the main chat waits on tasks that restarted.
    fn main_resume(&self) -> Option<HeldResume> {
        Some(HeldResume {
            nudge: Message::synthetic(self.main_nudge(true)?),
            starts: self.resumes_at_once(),
            resume: self.main == MainState::Working,
            limited: false,
        })
    }

    /// The main chat's reminder. `resuming` is whether the main-owned tasks
    /// are restarted with it, and then its heading names what resumed, since
    /// the transcript shows that heading as the resume's own row.
    pub fn main_nudge(&self, resuming: bool) -> Option<String> {
        if self.main == MainState::Idle {
            return None;
        }
        let lines = agent_lines(&self.dangling, &self.work, &JobOwner::Main, resuming);
        let summary = resuming.then(|| self.summary());
        nudge(
            self.cause,
            self.main == MainState::Working,
            &lines,
            summary.as_deref(),
        )
    }

    /// The prompt a restarted task continues with: the calls its transcript
    /// left open and its own cut-off jobs, which it picks back up itself.
    pub fn task_nudge(&self, job: &InterruptedJob) -> String {
        let owner = JobOwner::Child {
            invocation_id: job.invocation_id.clone(),
        };
        let dangling = self
            .work
            .dangling
            .get(&job.task_id)
            .map_or(&[][..], Vec::as_slice);
        let lines = agent_lines(dangling, &self.work, &owner, false);
        nudge(job.cause, true, &lines, None).unwrap_or_default()
    }

    /// What a resume picks back up, in a few words: "main turn, 2 tasks".
    pub fn summary(&self) -> String {
        let tasks = self.work.resumable().count();
        let main = match self.main {
            MainState::Working => Some(MAIN_TURN),
            MainState::AwaitingBackground if tasks == 0 => Some(MAIN_CHAT),
            MainState::AwaitingBackground => None,
            MainState::Idle if tasks == 0 => Some(BACKGROUND_WORK),
            MainState::Idle => None,
        }
        .map(str::to_owned);
        let tasks = match tasks {
            0 => None,
            1 => Some(ONE_TASK.to_owned()),
            count => Some(format!("{count} tasks")),
        };
        [main, tasks]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// What a reopened session says it found cut off, for a host to offer a
/// resume of what it did not pick back up itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InterruptedNotice {
    /// Whether a main turn was cut off.
    pub main: bool,
    /// The task_ids of the agent tasks the main chat started.
    pub tasks: Vec<String>,
    /// Whether those tasks were restarted, and the next run resumes the turn.
    pub resumed: bool,
}

impl InterruptedNotice {
    pub fn new(interruption: &Interruption, resumed: bool) -> Self {
        Self {
            main: interruption.main == MainState::Working,
            tasks: interruption
                .work
                .resumable()
                .map(|job| job.task_id.clone())
                .collect(),
            resumed,
        }
    }
}

/// What a reopened session found cut off, open until a run starts and resumes
/// or reports it, after which it no longer describes the session. The
/// [`InterruptedNotice`] itself is told once, to the first host client that
/// asks while it is open.
#[derive(Debug, Clone, Default)]
pub struct HeldNotice(Arc<Mutex<Held>>);

#[derive(Debug, Default)]
struct Held {
    untold: Option<InterruptedNotice>,
    open: bool,
}

impl HeldNotice {
    pub fn new(notice: InterruptedNotice) -> Self {
        Self(Arc::new(Mutex::new(Held {
            untold: Some(notice),
            open: true,
        })))
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the notice is still open and, for a client that `tells`, the
    /// notice itself if no client was told it yet.
    pub fn read(&self, tells: bool) -> (bool, Option<InterruptedNotice>) {
        let mut held = self.held();
        let untold = tells.then(|| held.untold.take()).flatten();
        (held.open, untold)
    }

    /// Closes the notice as a run starts, returning whether it was open.
    pub fn close(&self) -> bool {
        let mut held = self.held();
        held.untold = None;
        mem::take(&mut held.open)
    }
}

pub fn main_state(open_run: bool, work: &RestoredWork) -> MainState {
    if open_run {
        MainState::Working
    } else if work.owned_by(&JobOwner::Main).next().is_some() {
        MainState::AwaitingBackground
    } else {
        MainState::Idle
    }
}

/// A call of the transcript that never got its result, by id and tool name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanglingCall {
    pub call_id: String,
    pub tool: String,
    pub input: Value,
}

/// The calls of a stored transcript that no result answers, oldest first.
pub fn dangling_items(items: &[HistoryItem]) -> Vec<DanglingCall> {
    let answered: HashSet<&str> = items
        .iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolResult { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    items
        .iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolCall {
                call_id,
                name,
                input,
                ..
            } if !answered.contains(call_id.as_str()) => Some(DanglingCall {
                call_id: call_id.clone(),
                tool: name.clone(),
                input: input.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// What a call that never settled says once its session reopens.
pub fn interrupted_call_result(call_id: &str, work: &RestoredWork) -> String {
    if let Some(job) = work.agent_task(call_id) {
        return format!(
            "Interrupted: Caudra stopped while task `{}` ran. Its transcript was kept, and it continues in the background under the same task_id; its result arrives as a report.",
            job.task_id
        );
    }
    if let Some(shell) = work.shell(call_id) {
        return format!(
            "Interrupted: Caudra stopped while `{}` ran in {}. Its outcome is unknown and it was not run again; processes it detached may still be running.",
            shell.command, shell.workdir
        );
    }
    if let Some(run) = work.code_run(call_id) {
        return match &run.refused {
            None => CODE_RESUMES.to_owned(),
            Some(why) => format!(
                "Interrupted: Caudra stopped while this `code` run ran, and it cannot resume from its journal: {why}. Caudra did not run it again, and the calls it made may have had effects."
            ),
        };
    }
    CALL_INTERRUPTED.to_owned()
}

/// The result message answering `calls`, as a restore writes it.
fn interrupted_results(calls: &[DanglingCall], work: &RestoredWork) -> Message {
    Message {
        role: Role::User,
        content: calls
            .iter()
            .map(|call| ContentBlock::ToolResult {
                tool_use_id: call.call_id.clone(),
                content: interrupted_call_result(&call.call_id, work),
                is_error: true,
                output_ref: None,
            })
            .collect(),
        display_text: Some(String::new()),
        ..Default::default()
    }
}

/// Ends a transcript that stops on an assistant turn with open calls, answering
/// each with what [`interrupted_call_result`] says about it. Returns the calls it
/// closed.
pub fn close_interrupted_calls(
    messages: &mut Vec<Message>,
    work: &RestoredWork,
) -> Vec<DanglingCall> {
    let Some(last) = messages
        .last()
        .filter(|last| matches!(last.role, Role::Assistant))
    else {
        return Vec::new();
    };
    let calls: Vec<DanglingCall> = last
        .tool_uses()
        .map(|(id, name, input)| DanglingCall {
            call_id: id.to_owned(),
            tool: name.to_owned(),
            input: input.clone(),
        })
        .collect();
    if !calls.is_empty() {
        messages.push(interrupted_results(&calls, work));
    }
    calls
}

/// [`close_interrupted_calls`] for a stored transcript, before it is restored:
/// only the calls of its final group are answered, since a restore repairs any
/// earlier gap as it always has.
pub fn close_interrupted_items(
    items: &mut Vec<HistoryItem>,
    work: &RestoredWork,
) -> Vec<DanglingCall> {
    let Some(group_id) = items.last().map(|item| item.group_id) else {
        return Vec::new();
    };
    let group_start = items
        .iter()
        .rposition(|item| item.group_id != group_id)
        .map_or(0, |index| index + 1);
    let calls: Vec<DanglingCall> = dangling_items(&items[group_start..]);
    if calls.is_empty() {
        return calls;
    }
    let parent = items.last().map(|item| item.id);
    items.extend(expand_message(&interrupted_results(&calls, work), parent));
    calls
}

/// One line of the reminder for a call that never settled. `resuming` is whether Caudra resumes
/// what it can on its own.
pub fn call_line(call: &DanglingCall, work: &RestoredWork, resuming: bool) -> String {
    if let Some(shell) = work.shell(&call.call_id) {
        return format!(
            "`{}` call running `{}` in {}: outcome unknown, not run again",
            call.tool, shell.command, shell.workdir
        );
    }
    match work.code_run(&call.call_id) {
        Some(run) if run.refused.is_none() && resuming => format!(
            "`{}` call: resumed from its journal, and its result arrives as a report",
            call.tool
        ),
        _ => format!("`{}` call: effects unknown, not run again", call.tool),
    }
}

/// One line of the reminder for a job the agent started. `resumed` is whether
/// Caudra restarts it on its own.
pub fn job_line(job: &InterruptedJob, resumed: bool) -> String {
    match job.kind {
        JobKind::Agent if resumed => format!(
            "task `{}` ({}): resumed in the background from its saved transcript; its result arrives as a report",
            job.task_id,
            match job.background {
                true => "background",
                false => "was foreground",
            }
        ),
        JobKind::Agent => format!(
            "task `{}`: interrupted; continue it with `{TASK_TOOL}` and its task_id if it is still needed",
            job.task_id
        ),
        JobKind::Shell => format!(
            "background shell `{}`: interrupted, outcome unknown, not run again",
            job.label
        ),
        JobKind::Question => format!(
            "question `{}`: closed unanswered; ask again if you still need the answer",
            job.label
        ),
        JobKind::BrowserWait => format!("browser wait `{}`: {BROWSER_WAIT_INTERRUPTED}", job.label),
    }
}

/// The limit that ended a turn the session takes up again by itself, unless a person stopped it.
/// `model_held` says whether the space holds back the model of the turn. A budget that lets it run
/// refused another one, such as the one for compaction, and would refuse it again at once.
pub(crate) fn held_end(
    result: &Result<DoneReason, AgentError>,
    resume_interrupted: ResumeInterrupted,
    cancelled: bool,
    model_held: impl FnOnce() -> bool,
) -> Option<&Refusal> {
    let Err(AgentError::Refused(refusal)) = result else {
        return None;
    };
    let goes_on = resume_interrupted == ResumeInterrupted::Auto
        && !cancelled
        && match **refusal {
            Refusal::Paused { .. } => true,
            _ => refusal.is_temporary() && model_held(),
        };
    goes_on.then_some(refusal)
}

/// What resumes the turn `refusal` ended.
fn held_turn(refusal: &Refusal) -> HeldResume {
    HeldResume {
        nudge: Message::synthetic(format!(
            "{NUDGE_OPEN}{HEADING_DETAIL_SEPARATOR}{MAIN_TURN}\n{LIMIT_STOPPED}: {refusal}. {LIMIT_LIFTED}\n{RECONCILE}\n{NUDGE_CLOSE}"
        )),
        starts: true,
        resume: true,
        limited: true,
    }
}

/// What a person reads when `refusal` ends a turn that goes on by itself.
pub fn held_notice(refusal: &Refusal) -> String {
    let goes_on = match refusal {
        Refusal::Paused { .. } => GOES_ON_RESUMED,
        _ => GOES_ON_RAISED,
    };
    format!("{refusal}. {goes_on}")
}

/// Whether `message` is a [`held_notice`], for a front end that hears of the end by its text
/// alone.
pub fn is_held_notice(message: &str) -> bool {
    [GOES_ON_RESUMED, GOES_ON_RAISED]
        .iter()
        .any(|goes_on| message.ends_with(goes_on))
}

/// Whether `text` is the reminder a resumed agent reads first.
pub fn is_resume_nudge(text: &str) -> bool {
    text.strip_prefix(NUDGE_OPEN)
        .is_some_and(|rest| rest.starts_with('\n') || rest.starts_with(HEADING_DETAIL_SEPARATOR))
}

/// Whether `text` is the whole of a reminder [`Interruption::task_nudge`] writes, line by line:
/// its heading, the sentence on the stop, any interrupted lines under their heading, the
/// request to reconcile and the closing tag, and nothing else. A task restarted before its
/// reminder was kept as an observation kept this as its prompt, and only the whole of it tells
/// that apart from a prompt someone wrote.
pub fn is_task_nudge(text: &str) -> bool {
    let Some(body) = text
        .strip_prefix(NUDGE_OPEN)
        .and_then(|rest| rest.strip_prefix('\n'))
        .and_then(|rest| rest.strip_suffix(NUDGE_CLOSE))
        .and_then(|rest| rest.strip_suffix('\n'))
    else {
        return false;
    };
    let mut lines = body.split('\n');
    let stopped = lines.next().is_some_and(|line| {
        [CRASHED, SHUT_DOWN].into_iter().any(|stopped| {
            line.strip_prefix(stopped)
                .and_then(|rest| rest.strip_prefix(' '))
                .and_then(|rest| rest.strip_prefix(WHILE_WORKING))
                .and_then(|rest| rest.strip_prefix(". "))
                == Some(REOPENED)
        })
    });
    if !stopped || lines.next_back() != Some(RECONCILE) {
        return false;
    }
    match lines.next() {
        None => true,
        Some(INTERRUPTED_HEADING) => {
            let listed: Vec<_> = lines.collect();
            !listed.is_empty()
                && listed.iter().all(|line| {
                    line.strip_prefix(LINE_MARK)
                        .is_some_and(|item| !item.trim().is_empty())
                })
        }
        Some(_) => false,
    }
}

/// The reminder a resumed agent reads first, its heading followed by
/// `detail` when there is one. `None` when nothing it owned was cut off and
/// it was not working either.
pub fn nudge(
    cause: StopCause,
    working: bool,
    lines: &[String],
    detail: Option<&str>,
) -> Option<String> {
    if !working && lines.is_empty() {
        return None;
    }
    let mut text = String::from(NUDGE_OPEN);
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        text.push_str(HEADING_DETAIL_SEPARATOR);
        text.push_str(detail);
    }
    text.push('\n');
    let stopped = match cause {
        StopCause::Crash => CRASHED,
        StopCause::Shutdown => SHUT_DOWN,
    };
    let doing = match working {
        true => WHILE_WORKING,
        false => WHILE_WAITING,
    };
    text.push_str(&format!("{stopped} {doing}. {REOPENED}\n"));
    if !lines.is_empty() {
        text.push_str(INTERRUPTED_HEADING);
        text.push('\n');
        for line in lines {
            text.push_str(LINE_MARK);
            text.push_str(line);
            text.push('\n');
        }
    }
    text.push_str(RECONCILE);
    text.push('\n');
    text.push_str(NUDGE_CLOSE);
    Some(text)
}

/// What an agent's reminder lists: the calls its transcript left open and the
/// jobs `owner` started, as `resuming` restarts its agent tasks. A call that
/// started one of those jobs is listed once, as the job.
pub fn agent_lines(
    dangling: &[DanglingCall],
    work: &RestoredWork,
    owner: &JobOwner,
    resuming: bool,
) -> Vec<String> {
    let jobs: Vec<&InterruptedJob> = work.owned_by(owner).collect();
    let started: HashSet<&str> = jobs.iter().map(|job| job.call_id.as_str()).collect();
    dangling
        .iter()
        .filter(|call| !started.contains(call.call_id.as_str()))
        .map(|call| call_line(call, work, resuming))
        .chain(
            jobs.into_iter()
                .map(|job| job_line(job, resuming && job.kind == JobKind::Agent)),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use caudra_config::limits::LevelOwner;
    use caudra_storage::id::{ExecutionId, InvocationId, SpaceId};
    use caudra_storage::shell_history::{ShellExecutionOwner, ShellExecutionState};
    use std::pin::pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Wake, Waker};

    use futures_lite::future;
    use jiff::civil::Date;
    use serde_json::{from_value, json};
    use test_case::test_case;

    use super::*;

    const SHELL_CALL: &str = "call-shell";
    const TASK_CALL: &str = "call-task";
    const CODE_CALL: &str = "call-code";
    const CODE_RUN: &str = "run-code";
    const CODE_TOOL: &str = "code";
    const REFUSAL: &str = "its deadline passed";
    const AS_A_REPORT: &str = "arrives as a report";
    const TASK_ID: &str = "brave-otter";
    const COMMAND: &str = "cargo test";
    const WORKDIR: &str = "/repo";
    const BARE_HEADING: &str = "# Resumed after interruption";
    const RESUMED_HEADING: &str = "# Resumed after interruption: main turn, 1 task";
    const PASTED_QUESTION: &str = "why did the build stop?";
    const LISTED: &str =
        "background shell `cargo test`: interrupted, outcome unknown, not run again";

    fn job(kind: JobKind, owner: JobOwner, background: bool, cause: StopCause) -> InterruptedJob {
        InterruptedJob {
            task_id: TASK_ID.into(),
            invocation_id: InvocationId::generate().to_string(),
            call_id: TASK_CALL.into(),
            kind,
            owner,
            background,
            label: TASK_ID.into(),
            cause,
            restarts: 0,
            stopped_at: 0,
        }
    }

    fn shell() -> ShellExecutionRecord {
        ShellExecutionRecord {
            execution_id: ExecutionId::generate().to_string(),
            owner: ShellExecutionOwner::default(),
            call_id: SHELL_CALL.into(),
            command: COMMAND.into(),
            command_truncated: false,
            workdir: WORKDIR.into(),
            timeout_ms: None,
            created_at_ms: 0,
            finished_at_ms: None,
            state: ShellExecutionState::Interrupted,
            started: true,
            reason: None,
            eta: None,
        }
    }

    fn work() -> RestoredWork {
        RestoredWork {
            jobs: vec![job(JobKind::Agent, JobOwner::Main, false, StopCause::Crash)],
            shells: vec![shell()],
            ..RestoredWork::default()
        }
    }

    fn calls(ids: &[(&str, &str)]) -> Message {
        Message {
            role: Role::Assistant,
            content: ids
                .iter()
                .map(|(id, name)| ContentBlock::ToolUse {
                    id: (*id).into(),
                    name: (*name).into(),
                    input: json!({}),
                    thought_signature: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test_case(SHELL_CALL, COMMAND; "shell_names_its_command")]
    #[test_case(TASK_CALL, TASK_ID; "foreground_task_names_its_id")]
    #[test_case(CODE_CALL, CALL_INTERRUPTED; "unknown_call_is_generic")]
    fn interrupted_calls_say_what_became_of_them(call_id: &str, expected: &str) {
        assert!(interrupted_call_result(call_id, &work()).contains(expected));
    }

    fn code_work(refused: Option<&str>) -> RestoredWork {
        RestoredWork {
            code_runs: vec![InterruptedCodeRun {
                call_id: CODE_CALL.into(),
                run_id: CODE_RUN.into(),
                refused: refused.map(str::to_owned),
                deadline: None,
            }],
            ..RestoredWork::default()
        }
    }

    #[test_case(None, CODE_RESUMES ; "a_run_that_resumes")]
    #[test_case(Some(REFUSAL), REFUSAL ; "a_run_that_cannot_says_why")]
    fn an_interrupted_code_call_says_whether_its_run_resumes(
        refused: Option<&str>,
        expected: &str,
    ) {
        let result = interrupted_call_result(CODE_CALL, &code_work(refused));
        assert!(result.contains(expected), "{result}");
    }

    #[test_case(None, true => true ; "resumed")]
    #[test_case(None, false => false ; "left_for_later")]
    #[test_case(Some(REFUSAL), true => false ; "refused")]
    fn the_reminder_says_a_code_run_resumed_only_when_it_did(
        refused: Option<&str>,
        resuming: bool,
    ) -> bool {
        let call = DanglingCall {
            call_id: CODE_CALL.into(),
            tool: CODE_TOOL.into(),
            input: json!({}),
        };
        call_line(&call, &code_work(refused), resuming).contains(AS_A_REPORT)
    }

    #[test]
    fn a_stored_transcript_gets_its_final_calls_answered() {
        let mut items = expand_message(&Message::user("go".into()), None);
        items.extend(expand_message(
            &calls(&[(SHELL_CALL, "shell"), (CODE_CALL, "code")]),
            items.last().map(|item| item.id),
        ));
        let closed = close_interrupted_items(&mut items, &work());
        assert_eq!(closed.len(), 2);
        assert!(dangling_items(&items).is_empty());
        assert!(close_interrupted_items(&mut items, &work()).is_empty());
    }

    #[test]
    fn only_unanswered_calls_dangle() {
        let mut items = expand_message(&calls(&[(SHELL_CALL, "shell"), (CODE_CALL, "code")]), None);
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CODE_CALL.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        items.extend(expand_message(&result, items.last().map(|item| item.id)));
        assert_eq!(
            dangling_items(&items),
            [DanglingCall {
                call_id: SHELL_CALL.into(),
                tool: "shell".into(),
                input: json!({}),
            }]
        );
    }

    #[test]
    fn closing_an_open_turn_answers_every_call() {
        let mut messages = vec![
            Message::user("go".into()),
            calls(&[(SHELL_CALL, "shell"), (CODE_CALL, "code")]),
        ];
        let closed = close_interrupted_calls(&mut messages, &work());
        assert_eq!(closed.len(), 2);
        let results: Vec<&str> = messages[2]
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert!(results[0].contains(COMMAND));
        assert_eq!(results[1], CALL_INTERRUPTED);
        assert!(close_interrupted_calls(&mut messages, &work()).is_empty());
    }

    #[test_case(true, &[] => true; "working_alone_nudges")]
    #[test_case(false, &[] => false; "idle_with_nothing_is_silent")]
    #[test_case(false, &["x"] => true; "waiting_with_items_nudges")]
    fn nudge_appears_only_with_something_to_say(working: bool, lines: &[&str]) -> bool {
        let lines: Vec<String> = lines.iter().map(|line| (*line).into()).collect();
        nudge(StopCause::Crash, working, &lines, None).is_some()
    }

    #[test_case(true => Some(RESUMED_HEADING.to_owned()); "resuming_names_what_resumed")]
    #[test_case(false => Some(BARE_HEADING.to_owned()); "held_reminder_is_bare")]
    fn the_main_heading_names_what_resumed(resuming: bool) -> Option<String> {
        let run = StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at: None,
        };
        let interruption = Interruption::new(work(), Vec::new(), Some(&run), 0).unwrap();
        let nudge = interruption.main_nudge(resuming)?;
        assert!(is_resume_nudge(&nudge));
        nudge.lines().nth(1).map(str::to_owned)
    }

    #[test]
    fn a_task_heading_stays_bare() {
        let interruption = Interruption::new(work(), Vec::new(), None, 0).unwrap();
        let nudge = interruption.task_nudge(&interruption.work.jobs[0]);
        assert!(is_resume_nudge(&nudge));
        assert_eq!(nudge.lines().nth(1), Some(BARE_HEADING));
    }

    fn listing_reminder() -> String {
        nudge(StopCause::Crash, true, &[LISTED.into()], None).unwrap()
    }

    #[test_case(nudge(StopCause::Shutdown, true, &[], None).unwrap(); "a_shutdown_with_nothing_listed")]
    #[test_case(listing_reminder(); "a_crash_with_a_listed_job")]
    #[test_case(nudge(StopCause::Crash, true, &[LISTED.into(), LISTED.into()], None).unwrap(); "a_crash_with_two_listed_jobs")]
    fn a_task_reminder_is_told_by_its_whole(text: String) {
        assert!(is_task_nudge(&text));
    }

    #[test_case(format!("{NUDGE_OPEN}\n{PASTED_QUESTION}"); "its_heading_over_a_question")]
    #[test_case(format!("{NUDGE_OPEN}: {PASTED_QUESTION}"); "its_heading_naming_a_question")]
    #[test_case(format!("{}\n{PASTED_QUESTION}", nudge(StopCause::Shutdown, true, &[], None).unwrap()); "a_whole_reminder_and_a_question")]
    #[test_case(nudge(StopCause::Shutdown, true, &[], Some(PASTED_QUESTION)).unwrap(); "a_main_reminder_with_a_summary")]
    #[test_case(nudge(StopCause::Shutdown, false, &[LISTED.into()], None).unwrap(); "a_reminder_while_waiting")]
    #[test_case([listing_reminder(), listing_reminder()].join("\n"); "two_listing_reminders_pasted")]
    #[test_case(listing_reminder().replacen(LISTED, &format!("{LISTED}\n{PASTED_QUESTION}"), 1); "a_question_among_the_listed_lines")]
    fn a_prompt_quoting_a_reminder_is_no_task_reminder(text: String) {
        assert!(!is_task_nudge(&text));
    }

    const SPACE: &str = "Acme";

    fn acme() -> LevelOwner {
        LevelOwner::Space {
            id: SpaceId::generate(),
            name: SPACE.into(),
        }
    }

    fn paused() -> Refusal {
        Refusal::Paused { by: acme() }
    }

    fn spent() -> Refusal {
        Refusal::Spent {
            by: acme(),
            budget: from_value(json!({"usd": 20, "per": "day"})).unwrap(),
            next: Date::constant(2026, 12, 25),
        }
    }

    #[test_case(paused(), "The space \"Acme\" is paused. This turn goes on when the space is resumed."; "paused")]
    #[test_case(spent(), "The space \"Acme\" has spent its budget of $20 a day; it starts over on 2026-12-25 (UTC). This turn goes on then, or as soon as the budget is raised."; "spent")]
    fn a_held_notice_is_recognised(refusal: Refusal, text: &str) {
        let notice = held_notice(&refusal);
        assert_eq!(notice, text);
        assert!(is_held_notice(&notice));
        assert!(!is_held_notice(&refusal.to_string()));
    }

    #[test]
    fn a_held_turn_names_its_limit() {
        const LIMIT_LINE: &str = "This turn stopped because of a limit: The space \"Acme\" is paused. The limit no longer holds.";
        let held = held_turn(&paused());
        let nudge = held.nudge.first_text_content().unwrap();
        assert!(is_resume_nudge(nudge), "{nudge}");
        assert_eq!(nudge.lines().nth(2), Some(LIMIT_LINE));
    }

    #[test_case(paused(), ResumeInterrupted::Auto, false, true => true; "a_pause")]
    #[test_case(paused(), ResumeInterrupted::Auto, false, false => true; "a_pause_that_is_over")]
    #[test_case(paused(), ResumeInterrupted::Auto, true, true => false; "a_pause_beside_a_persons_stop")]
    #[test_case(paused(), ResumeInterrupted::Ask, false, true => false; "a_pause_under_ask")]
    #[test_case(spent(), ResumeInterrupted::Auto, false, true => true; "a_spent_budget")]
    #[test_case(spent(), ResumeInterrupted::Auto, false, false => false; "a_budget_another_model_spent")]
    #[test_case(Refusal::Gone, ResumeInterrupted::Auto, false, true => false; "a_lasting_limit")]
    fn only_a_passing_limit_holds_a_turn(
        refusal: Refusal,
        resume_interrupted: ResumeInterrupted,
        cancelled: bool,
        model_held: bool,
    ) -> bool {
        let ended = Err(refusal.into());
        held_end(&ended, resume_interrupted, cancelled, || model_held).is_some()
    }

    #[test_case("<system-reminder>\n# Background work\n</system-reminder>"; "another_reminder")]
    #[test_case("<system-reminder>\n# Resumed after interruptions\n</system-reminder>"; "a_longer_heading")]
    #[test_case("# Resumed after interruption\n"; "untagged_text")]
    fn other_text_is_no_resume_nudge(text: &str) {
        assert!(!is_resume_nudge(text));
    }

    #[test_case(true, JobOwner::Main => MainState::Working; "open_run")]
    #[test_case(false, JobOwner::Main => MainState::AwaitingBackground; "main_owned_job")]
    #[test_case(false, JobOwner::Child { invocation_id: TASK_ID.into() } => MainState::Idle; "child_owned_job")]
    fn main_state_follows_the_open_run_and_its_jobs(open: bool, owner: JobOwner) -> MainState {
        let work = RestoredWork {
            jobs: vec![job(JobKind::Agent, owner, true, StopCause::Crash)],
            ..RestoredWork::default()
        };
        main_state(open, &work)
    }

    #[test_case(&[StopCause::Shutdown, StopCause::Shutdown] => StopCause::Shutdown; "all_shut_down")]
    #[test_case(&[StopCause::Shutdown, StopCause::Crash] => StopCause::Crash; "one_crashed")]
    #[test_case(&[] => StopCause::Crash; "nothing_recorded")]
    fn the_cause_is_shutdown_only_when_every_job_says_so(causes: &[StopCause]) -> StopCause {
        RestoredWork {
            jobs: causes
                .iter()
                .map(|cause| job(JobKind::Agent, JobOwner::Main, true, *cause))
                .collect(),
            ..RestoredWork::default()
        }
        .cause()
    }

    const MAX_AGE_HOURS: u64 = 24;
    const MAIN_WORKING: bool = true;
    const MAIN_WAITING: bool = false;

    fn interrupted_run(attempts: u32, shut_down: bool) -> Interruption {
        let run = StoredOpenRun {
            started_at: 0,
            resume_attempts: attempts,
            shut_down_at: shut_down.then_some(0),
        };
        Interruption::new(RestoredWork::default(), Vec::new(), Some(&run), 0).unwrap()
    }

    #[test_case(ResumeInterrupted::Auto, 0, false, 1, false => ResumeInterrupted::Auto; "fresh_work_resumes")]
    #[test_case(ResumeInterrupted::Auto, 1, false, 1, false => ResumeInterrupted::Ask; "a_resume_already_crashed")]
    #[test_case(ResumeInterrupted::Auto, 1, true, 1, false => ResumeInterrupted::Auto; "a_resume_quit_cleanly")]
    #[test_case(ResumeInterrupted::Auto, 0, false, 25, false => ResumeInterrupted::Ask; "older_than_the_max_age")]
    #[test_case(ResumeInterrupted::Auto, 0, false, 1, true => ResumeInterrupted::Ask; "wakes_suppressed")]
    #[test_case(ResumeInterrupted::Off, 1, false, 25, true => ResumeInterrupted::Off; "off_stays_off")]
    fn auto_asks_behind_its_guards(
        configured: ResumeInterrupted,
        attempts: u32,
        shut_down: bool,
        hours_ago: u64,
        wakes_suppressed: bool,
    ) -> ResumeInterrupted {
        interrupted_run(attempts, shut_down).choice(
            configured,
            MAX_AGE_HOURS,
            hours_ago * SECS_PER_HOUR,
            wakes_suppressed,
        )
    }

    #[test_case(true, true => (MAIN_WORKING, vec![TASK_ID.to_owned()], true); "resumed_turn_and_task")]
    #[test_case(false, false => (MAIN_WAITING, vec![TASK_ID.to_owned()], false); "waiting_and_left")]
    fn the_notice_names_what_a_host_could_resume(
        open: bool,
        resumed: bool,
    ) -> (bool, Vec<String>, bool) {
        let run = StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at: None,
        };
        let interruption = Interruption::new(work(), Vec::new(), open.then_some(&run), 0).unwrap();
        let notice = InterruptedNotice::new(&interruption, resumed);
        (notice.main, notice.tasks, notice.resumed)
    }

    #[test]
    fn nothing_cut_off_is_no_interruption() {
        assert!(Interruption::new(RestoredWork::default(), Vec::new(), None, 0).is_none());
    }

    #[test]
    fn the_summary_counts_what_resumes() {
        let mut work = work();
        work.jobs[0].background = true;
        work.jobs
            .push(job(JobKind::Agent, JobOwner::Main, true, StopCause::Crash));
        let run = StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at: Some(0),
        };
        let interruption = Interruption::new(work, Vec::new(), Some(&run), 0).unwrap();
        assert_eq!(interruption.summary(), "main turn, 2 tasks");
        assert_eq!(interruption.cause, StopCause::Shutdown);
    }

    #[test]
    fn a_task_nudge_lists_only_its_own_children() {
        let mut work = RestoredWork::default();
        let parent = job(JobKind::Agent, JobOwner::Main, true, StopCause::Crash);
        let owner = JobOwner::Child {
            invocation_id: parent.invocation_id.clone(),
        };
        work.jobs
            .push(job(JobKind::Shell, owner, true, StopCause::Crash));
        work.jobs.push(parent.clone());
        let interruption = Interruption::new(work, Vec::new(), None, 0).unwrap();
        let nudge = interruption.task_nudge(&parent);
        assert_eq!(nudge.matches("\n- ").count(), 1);
        assert!(nudge.contains("background shell"));
    }

    #[test_case(false; "foreground")]
    #[test_case(true; "background_launched_beside_an_open_call")]
    fn a_task_is_listed_once_as_resumed(background: bool) {
        let mut work = work();
        work.jobs[0].background = background;
        let dangling = [DanglingCall {
            call_id: TASK_CALL.into(),
            tool: TASK_TOOL.into(),
            input: json!({}),
        }];
        let lines = agent_lines(&dangling, &work, &JobOwner::Main, true);
        assert_eq!(lines, [job_line(&work.jobs[0], true)]);
    }

    #[test]
    fn a_task_nudge_names_the_calls_its_transcript_left_open() {
        let mut work = work();
        work.dangling.insert(
            TASK_ID.into(),
            vec![DanglingCall {
                call_id: SHELL_CALL.into(),
                tool: "shell".into(),
                input: json!({}),
            }],
        );
        let interruption = Interruption::new(work, Vec::new(), None, 0).unwrap();
        let nudge = interruption.task_nudge(&interruption.work.jobs[0]);
        assert!(nudge.contains(COMMAND));
    }

    #[derive(Clone, Default)]
    struct CountingResumer(Arc<Mutex<usize>>);

    impl Resumer for CountingResumer {
        fn resume_task(&mut self, _: &InterruptedJob, _: String) {
            *self.0.lock().unwrap() += 1;
        }

        fn resume_code(&mut self, _: CodeResume) {}
    }

    const ONE_RESUME: &str = "the work must restart once across the tabs that race to resume it";
    const NO_PENDING_NOTICE: &str = "a tab joining after the resume must see none pending";
    const REFUSED: &str = "a resume nothing awaits must be refused";
    const RUN_ENDS_OFFER: &str =
        "a run that starts before any resume must end the offer, never one already asked for";
    const WOKEN: &str = "a session waiting on the work must wake when a tab asks to resume it";

    #[derive(Default)]
    struct WakeFlag(AtomicBool);

    impl Wake for WakeFlag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn awaiting() -> RestoredInterruption {
        let run = StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at: None,
        };
        let interruption = Interruption::new(work(), Vec::new(), Some(&run), 0).unwrap();
        let restored = RestoredInterruption::default();
        restored.reopen(Reopened::Awaiting, interruption);
        restored
    }

    /// The tab that resumes the work itself and the one that asks the session race: whichever
    /// comes first resumes it, and the other resumes nothing.
    #[test_case(true, false; "the_tab_claims_first")]
    #[test_case(false, false; "the_session_is_asked_first")]
    #[test_case(false, true; "the_session_resumed_first")]
    fn a_resume_two_tabs_race_restarts_the_work_once(tab_first: bool, session_resumed: bool) {
        let restored = awaiting();
        let resumer = CountingResumer::default();
        let session_resumes = || {
            smol::block_on(future::poll_once(restored.owed(|| Some(resumer.clone()))));
        };
        let mut restarted_by_tab = 0;
        if tab_first {
            restarted_by_tab += usize::from(restored.claim_resume());
            restored.resume().unwrap();
        } else {
            restored.resume().unwrap();
            if session_resumed {
                session_resumes();
            }
            restarted_by_tab += usize::from(restored.claim_resume());
        }
        session_resumes();

        let restarted_by_session = *resumer.0.lock().unwrap();
        assert_eq!(restarted_by_tab + restarted_by_session, 1, "{ONE_RESUME}");
        assert_eq!(restored.resume_owed(), !tab_first, "{ONE_RESUME}");
        assert_eq!(
            restored.resume_offer(),
            ResumeOffer::Resumed,
            "{ONE_RESUME}"
        );
    }

    #[test]
    fn a_tab_joining_after_the_resume_sees_none_pending() {
        let restored = awaiting();
        let pending = restored.view().and_then(|view| view.reopened);

        restored.resume().unwrap();

        assert_eq!(pending, Some(Reopened::Awaiting));
        assert_eq!(
            restored.view().map(|view| view.reopened),
            Some(None),
            "{NO_PENDING_NOTICE}"
        );
    }

    #[test]
    fn a_session_waiting_on_the_work_wakes_when_a_tab_asks_to_resume_it() {
        let restored = awaiting();
        let resumer = CountingResumer::default();
        let flag = Arc::new(WakeFlag::default());
        let waker = Waker::from(Arc::clone(&flag));
        let mut owed = pin!(restored.owed(|| Some(resumer.clone())));
        let waiting = owed
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending();

        restored.resume().unwrap();

        assert!(waiting, "{WOKEN}");
        assert!(flag.0.load(Ordering::SeqCst), "{WOKEN}");
    }

    #[test_case(false => (ResumeOffer::Superseded, false, false); "nothing_asked")]
    #[test_case(true => (ResumeOffer::Resumed, true, true); "a_tab_asked")]
    fn a_run_starting_before_any_resume_ends_the_offer(asked: bool) -> (ResumeOffer, bool, bool) {
        let restored = awaiting();
        let resumer = CountingResumer::default();
        if asked {
            restored.resume().unwrap();
        }

        restored.supersede();

        assert!(!restored.claim_resume(), "{RUN_ENDS_OFFER}");
        assert_eq!(
            restored.view().map(|view| view.reopened),
            Some(None),
            "{RUN_ENDS_OFFER}"
        );
        (
            restored.resume_offer(),
            restored.resume().is_ok(),
            smol::block_on(future::poll_once(restored.owed(|| Some(resumer.clone())))).is_some(),
        )
    }

    #[test_case(None; "nothing_found")]
    #[test_case(Some(Reopened::Told); "told")]
    #[test_case(Some(Reopened::Resuming { at_once: true }); "resumed_by_the_session")]
    fn a_resume_nothing_awaits_is_refused(reopened: Option<Reopened>) {
        let restored = RestoredInterruption::default();
        if let Some(reopened) = reopened {
            let interruption = Interruption::new(work(), Vec::new(), None, 0).unwrap();
            restored.reopen(reopened, interruption);
        }
        assert_eq!(
            restored.resume(),
            Err(NOTHING_AWAITS_RESUME.to_owned()),
            "{REFUSED}"
        );
    }
}
