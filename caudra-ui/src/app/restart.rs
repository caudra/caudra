//! A session reopened after Caudra stopped in the middle of work: the notice
//! that says what was cut off, and the resume that picks the main turn and the
//! tasks it started back up, at once or on `/continue`.

use std::mem;
use std::path::Path;
use std::sync::Arc;

use caudra_agent::CancelToken;
use caudra_agent::automation::clock::{Clock, SystemClock};
use caudra_agent::code::resume::{self, CodeResume};
use caudra_agent::native::TakenReopened;
use caudra_agent::restart::{
    DanglingCall, InterruptedJob, Interruption, MainState, Reopened, ReopenedView,
    RestoredInterruption, RestoredWork, ResumeOffer, Resumer,
};
use caudra_agent::session::control::SessionRequest;
use caudra_automation::event::StartedBy;
use caudra_config::ResumeInterrupted;
use caudra_providers::{Message, RequestOptions};
use caudra_storage::id::CaudraId;
use caudra_storage::now_epoch;
use caudra_storage::sessions::{StoredOpenRun, StoredSubagent, StoredSubagentOutcome};
use tracing::{info, warn};

use super::App;
use super::session::render_subagent_displays;
use super::tasks::TaskOutcome;
use crate::chat::INTERRUPTED_TEXT;
use crate::components::{Action, DisplayMessage, DisplayRole};

pub(crate) const RESUMED_NOTICE: &str = "Resumed after interruption: ";
pub(crate) const INTERRUPTED_NOTICE: &str = "Interrupted when Caudra stopped: ";
pub(crate) const ASK_HINT: &str = "/continue resumes it";

impl App {
    /// Takes what the reopened session's runtime found cut off. `configured`
    /// and `max_age_hours` are `[agent] resume_interrupted` and
    /// `resume_max_age_hours`.
    pub(crate) fn restore_interruption(
        &mut self,
        mut work: RestoredWork,
        dangling: Vec<DanglingCall>,
        configured: ResumeInterrupted,
        max_age_hours: u64,
    ) {
        let code_reports = mem::take(&mut work.code_reports);
        if !code_reports.is_empty() {
            smol::spawn(resume::redeliver(
                self.storage.clone(),
                self.state.session.id,
                code_reports,
            ))
            .detach();
        }
        self.interrupted = None;
        if !work.recovered.is_empty()
            && self.automatic_wakes_suppressed
            && self.wakes_suppressed_reason.is_none()
        {
            info!(
                session_id = %self.state.session.id,
                recovered = ?work.recovered,
                "resumed automatic wakes an earlier build held after losing task results"
            );
            self.automatic_wakes_suppressed = false;
        }
        self.restore_interrupted_chats(&work);
        let (code_resumes, strays) = resume::plan(&work, &dangling);
        self.abandon_code_runs(strays);
        let open_run = self.state.session.meta.open_run.as_ref();
        let Some(interruption) =
            Interruption::new(work, dangling, open_run, self.state.session.updated_at)
        else {
            self.state.session_mut().set_open_run(None);
            return;
        };
        // The session's runtime owns the resume. One it started already opened a run of its own,
        // which this record now holds in place of the one the shutdown cut off.
        let session_resumes = self
            .session_reminder
            .as_ref()
            .is_some_and(RestoredInterruption::session_resumes);
        let choice = match session_resumes {
            true => ResumeInterrupted::Auto,
            false => interruption.choice(
                configured,
                max_age_hours,
                now_epoch(),
                self.automatic_wakes_suppressed,
            ),
        };
        info!(
            session_id = %self.state.session.id,
            main = ?interruption.main,
            cause = ?interruption.cause,
            tasks = interruption.work.resumable().count(),
            shells = interruption.work.shells.len(),
            attempts = interruption.attempts,
            ?configured,
            ?choice,
            session_resumes,
            "session reopened with interrupted work"
        );
        match interruption.reopened(choice) {
            Reopened::Told => {
                self.abandon_code_runs(code_resumes.into_iter().map(|run| run.run_id).collect());
                self.state.session_mut().set_open_run(None);
                self.notice(format!("{INTERRUPTED_NOTICE}{}", interruption.summary()));
            }
            Reopened::Awaiting => {
                self.notice(format!(
                    "{INTERRUPTED_NOTICE}{} ({ASK_HINT})",
                    interruption.summary()
                ));
                self.interrupted = Some(interruption);
            }
            Reopened::Resuming { .. } => self.resumed_by_session(&interruption),
        }
    }

    /// Takes what the host's reopening found cut off, on a tab of a session another host runs,
    /// as the host's own tab shows it. Work a tab already resumed shows no notice.
    pub(crate) fn restore_reopened(&mut self, TakenReopened { view, transcripts }: TakenReopened) {
        self.restore_interrupted_chats(&RestoredWork {
            jobs: view.chats.clone(),
            transcripts,
            ..RestoredWork::default()
        });
        match view.reopened {
            Some(Reopened::Told) => self.notice(format!("{INTERRUPTED_NOTICE}{}", view.summary)),
            Some(Reopened::Awaiting) => {
                self.notice(format!("{INTERRUPTED_NOTICE}{} ({ASK_HINT})", view.summary));
                self.remote_resume = Some(view);
            }
            Some(Reopened::Resuming { .. }) => self.resumed_elsewhere(&view),
            None => {}
        }
    }

    /// Asks the host's session to resume what `/continue` offers, which it does once whichever
    /// tab asks first. A refusal is flashed as a task kill's is.
    fn ask_host_to_resume(&mut self, view: ReopenedView) {
        self.ask_runtime_then(
            |reply| SessionRequest::ResumeInterrupted { reply },
            move |app, resumed| match resumed {
                Ok(()) => app.resumed_elsewhere(&view),
                Err(error) => app.flash(error.to_string()),
            },
        );
    }

    fn resumed_elsewhere(&mut self, view: &ReopenedView) {
        if !view.at_once {
            self.notice(format!("{RESUMED_NOTICE}{}", view.summary));
        }
    }

    /// What the session resumed on its own, or another tab resumed, leaves to this one.
    fn resumed_by_session(&mut self, interruption: &Interruption) {
        if interruption.main != MainState::Working {
            self.state.session_mut().set_open_run(None);
        }
        if !interruption.resumes_at_once() {
            self.notice(format!("{RESUMED_NOTICE}{}", interruption.summary()));
        }
    }

    /// Drops the resume this tab offers once another tab resumed the work, or a run started
    /// before anything did.
    pub(crate) fn sync_interrupted(&mut self) -> bool {
        let offer = match &self.session_reminder {
            Some(reminder) if self.interrupted.is_some() || self.remote_resume.is_some() => {
                reminder.resume_offer()
            }
            _ => ResumeOffer::Open,
        };
        if offer == ResumeOffer::Open {
            return false;
        }
        let resumed = offer == ResumeOffer::Resumed;
        if let Some(interruption) = self.interrupted.take().filter(|_| resumed) {
            self.resumed_by_session(&interruption);
        }
        if let Some(view) = self.remote_resume.take().filter(|_| resumed) {
            self.resumed_elsewhere(&view);
        }
        true
    }

    /// Restarts the tasks the main chat started, then the main turn itself
    /// when one was running. A main chat that was only waiting gets its
    /// reminder with the next run, which the first report a restarted task
    /// sends starts. The reminder's row names what resumed, so the notice
    /// saying it shows only while the reminder is held back.
    pub(crate) fn resume_interrupted(&mut self) -> Vec<Action> {
        if let Some(view) = self.remote_resume.take() {
            self.ask_host_to_resume(view);
            return Vec::new();
        }
        let Some(interruption) = self.interrupted.take() else {
            return Vec::new();
        };
        if !self
            .session_reminder
            .as_ref()
            .is_none_or(RestoredInterruption::claim_resume)
        {
            self.resumed_by_session(&interruption);
            return Vec::new();
        }
        interruption.resume_work(self);
        let nudge = interruption.main_nudge(true).map(Message::synthetic);
        let reminds = nudge.is_some();
        let held_back = interruption.main == MainState::AwaitingBackground
            && interruption.work.resumable().next().is_some();
        if let Some(session_reminder) = &self.session_reminder {
            session_reminder.hand_over(nudge.clone().filter(|_| held_back));
        }
        let actions = match interruption.main {
            MainState::Working => {
                let mut input = self.continuation_input();
                input.resume = true;
                input.preamble.extend(nudge);
                self.start_run(input, String::new(), StartedBy::Resume)
            }
            _ if held_back => {
                self.state.session_mut().set_open_run(None);
                Vec::new()
            }
            MainState::AwaitingBackground | MainState::Idle => {
                self.state.session_mut().set_open_run(None);
                match nudge {
                    Some(nudge) => self.start_mailbox_run(vec![nudge], StartedBy::Resume),
                    None => Vec::new(),
                }
            }
        };
        if !reminds || actions.is_empty() {
            self.notice(format!("{RESUMED_NOTICE}{}", interruption.summary()));
        }
        actions
    }

    /// Records a main run as open, so a session that reopens with it still
    /// set knows the run was cut off.
    pub(super) fn open_run(&mut self, resumed: bool) {
        let run = StoredOpenRun::start(
            self.state.session.meta.open_run.as_ref(),
            resumed,
            SystemClock::new().now_ms(),
        );
        self.state.session_mut().set_open_run(Some(run));
        if !resumed {
            self.interrupted = None;
            self.remote_resume = None;
        } else if let Some(view) = self.remote_resume.take() {
            self.resumed_elsewhere(&view);
        }
    }

    /// A run that ended on its own leaves nothing to resume. One a shutdown
    /// cut off stays open for the next start.
    pub(super) fn settle_open_run(&mut self) {
        if self.state.session.meta.open_run.is_some() {
            let settled = StoredOpenRun::settle(self.state.session.meta.open_run.clone());
            self.state.session_mut().set_open_run(settled);
        }
    }

    /// Whether a shutdown is cutting the open run off, so its cancel is no stop
    /// the user asked for.
    pub(super) fn shutting_down(&self) -> bool {
        self.state
            .session
            .meta
            .open_run
            .as_ref()
            .is_some_and(|run| run.shut_down_at.is_some())
    }

    pub(super) fn mark_open_run_shut_down(&mut self) {
        if let Some(mut run) = self.state.session.meta.open_run.clone() {
            run.shut_down_at = Some(SystemClock::new().now_ms());
            self.state.session_mut().set_open_run(Some(run));
        }
    }

    /// Shows each interrupted agent task's saved transcript as a chat of its
    /// own, which a resume then carries on in place.
    fn restore_interrupted_chats(&mut self, work: &RestoredWork) {
        let restorable: Vec<_> = work
            .jobs
            .iter()
            .filter(|job| !self.chat_index.contains_key(&job.task_id))
            .filter_map(|job| {
                let transcript = work.transcripts.get(&job.task_id)?;
                let subagent = StoredSubagent {
                    tool_use_id: job.task_id.clone(),
                    parent_tool_use_id: Some(job.call_id.clone()),
                    root_tool_use_id: Some(job.call_id.clone()),
                    name: job.label.clone(),
                    model: None,
                    thinking: None,
                    fast: false,
                    outcome: StoredSubagentOutcome::Unknown,
                };
                Some((subagent, Arc::new(crate::history_items(transcript))))
            })
            .collect();
        if restorable.is_empty() {
            return;
        }
        let rendered = render_subagent_displays(
            &restorable,
            &[],
            self.state.session.tool_outputs(),
            &self.ui_config.tool_output_lines,
            self.ui_config.show_reminders,
            Path::new(&self.state.session.cwd),
        );
        for ((subagent, _), (display, items)) in restorable.into_iter().zip(rendered) {
            self.push_restored_subagent(
                subagent,
                display,
                items,
                (TaskOutcome::Unknown, INTERRUPTED_TEXT),
            );
        }
        self.sync_subagents();
    }

    fn notice(&mut self, text: String) {
        self.main_chat()
            .push(DisplayMessage::new(DisplayRole::Notice, text));
    }

    fn restart_task(&mut self, job: &InterruptedJob, prompt: String) {
        let (Some(runtime), Some(host), Some(events)) = (
            self.background.clone(),
            self.task_host.clone(),
            self.session_event_tx.clone(),
        ) else {
            warn!(task_id = %job.task_id, "interrupted task not resumed: background tasks are unavailable");
            return;
        };
        let plan = self.state.plan.target();
        let workflow = self.workflow.runtime_handle();
        let opts = RequestOptions {
            thinking: self.state.thinking.clone(),
            fast: self.state.fast,
            ..RequestOptions::default()
        };
        let job = job.clone();
        smol::spawn(async move {
            let call_id = CaudraId::generate().to_string();
            let (_trigger, cancel) = CancelToken::new();
            let resumed = async {
                let mut ctx =
                    crate::agent::task_context(&host, workflow.as_ref(), cancel, events, &call_id)
                        .await?;
                ctx.plan = plan;
                ctx.opts = opts;
                ctx.jobs = Some(runtime.main_scope());
                runtime
                    .resume_interrupted(&ctx, &job, call_id.clone(), prompt)
                    .await
            };
            match resumed.await {
                Ok(card) => info!(task_id = %card.task_id, invocation_id = %card.invocation_id, "interrupted task resumed"),
                Err(error) => warn!(task_id = %job.task_id, %error, "interrupted task did not resume"),
            }
        })
        .detach();
    }

    /// Picks a `code` run a crash cut off back up from its journal, its result mailed to the main
    /// chat as a report.
    fn resume_code_run(&mut self, code_resume: CodeResume) {
        let (Some(host), Some(events)) = (self.task_host.clone(), self.session_event_tx.clone())
        else {
            warn!(run_id = %code_resume.run_id, "interrupted code run not resumed: background tasks are unavailable");
            self.abandon_code_runs(vec![code_resume.run_id]);
            return;
        };
        let plan = self.state.plan.target();
        let workflow = self.workflow.runtime_handle();
        let state_dir = self.storage.clone();
        let session = self.state.session.id;
        smol::spawn(async move {
            let (_trigger, cancel) = CancelToken::new();
            let context = crate::agent::task_context(
                &host,
                workflow.as_ref(),
                cancel,
                events,
                &code_resume.call_id,
            )
            .await;
            match context {
                Ok(mut ctx) => {
                    ctx.plan = plan;
                    resume::resume(&ctx, state_dir, session, code_resume).await;
                }
                Err(error) => {
                    warn!(run_id = %code_resume.run_id, %error, "interrupted code run did not resume");
                    resume::abandon(state_dir, vec![code_resume.run_id]).await;
                }
            }
        })
        .detach();
    }

    fn abandon_code_runs(&self, run_ids: Vec<String>) {
        if !run_ids.is_empty() {
            smol::spawn(resume::abandon(self.storage.clone(), run_ids)).detach();
        }
    }
}

impl Resumer for App {
    fn resume_task(&mut self, job: &InterruptedJob, prompt: String) {
        self.restart_task(job, prompt);
    }

    fn resume_code(&mut self, code_resume: CodeResume) {
        self.resume_code_run(code_resume);
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::restart::{
        InterruptedJob, Interruption, Reopened, ReopenedView, RestoredInterruption, RestoredWork,
        ResumeOffer, StopCause,
    };
    use caudra_agent::{AgentEvent, DoneReason, QueueConsumedItem, QueueItemId};
    use caudra_config::ResumeInterrupted;
    use caudra_providers::TokenUsage;
    use caudra_storage::background::{JobKind, JobOwner};
    use caudra_storage::now_epoch;
    use caudra_storage::sessions::{SessionMeta, StoredOpenRun};
    use test_case::test_case;

    use super::super::App;
    use super::super::tasks::{
        WAKES_SUPPRESSED_RUNTIME_FAILED, WAKES_SUPPRESSED_STOP_REQUESTED, restored_wake_suppression,
    };
    use super::super::tests::{agent_msg, start_queued_run, streaming_app, test_app};
    use super::RESUMED_NOTICE;
    use crate::components::DisplayRole;

    const MAX_AGE_HOURS: u64 = 24;
    const SHELL_TASK: &str = "shell-1";
    const MAIN_TASK: &str = "brave-otter";
    const QUEUED_PROMPT: &str = "queued before the restart";
    const QUEUED_RUN_OPENS: &str = "a run the queue starts must be open, so a crash resumes it";
    const SETTLE_UNWRITTEN: &str =
        "an open-run change must move the revision, or the save is skipped";
    const FINISHED_RESTORES: &str = "a finished run must not restore as interrupted";
    const ONE_RESUME: &str = "a tab must resume nothing another tab resumed";
    const OFFER_DROPPED: &str = "a tab must drop its resume once another tab resumed the work";
    const OFFER_ENDED: &str = "a run another tab started must end this tab's resume unannounced";
    const REMOTE_OFFER_ENDED: &str = "a run starting on the host must end a remote tab's resume, announced as the host's tab does";

    fn reopened(open_run: Option<u32>, work: RestoredWork, configured: ResumeInterrupted) -> App {
        let mut app = test_app();
        let session = app.state.session_mut();
        session.updated_at = now_epoch();
        session.meta.open_run = open_run.map(|resume_attempts| StoredOpenRun {
            started_at: 0,
            resume_attempts,
            shut_down_at: None,
        });
        app.restore_interruption(work, Vec::new(), configured, MAX_AGE_HOURS);
        app
    }

    fn shell_job() -> InterruptedJob {
        InterruptedJob {
            task_id: SHELL_TASK.into(),
            invocation_id: SHELL_TASK.into(),
            call_id: SHELL_TASK.into(),
            kind: JobKind::Shell,
            owner: JobOwner::Main,
            background: true,
            label: SHELL_TASK.into(),
            cause: StopCause::Crash,
            restarts: 0,
            stopped_at: now_epoch(),
        }
    }

    fn main_task() -> InterruptedJob {
        InterruptedJob {
            task_id: MAIN_TASK.into(),
            invocation_id: MAIN_TASK.into(),
            call_id: MAIN_TASK.into(),
            kind: JobKind::Agent,
            background: true,
            label: MAIN_TASK.into(),
            ..shell_job()
        }
    }

    fn resumed_notices(app: &mut App) -> usize {
        let chat = app.main_chat();
        (0..chat.message_count())
            .filter_map(|index| chat.message_at(index))
            .filter(|message| {
                message.role == DisplayRole::Notice && message.text.starts_with(RESUMED_NOTICE)
            })
            .count()
    }

    #[test_case(Some(0), Vec::new() => 0; "a_resumed_turn_shows_its_reminder_instead")]
    #[test_case(None, vec![main_task()] => 1; "a_reminder_held_for_restarted_tasks_leaves_the_notice")]
    fn the_resume_notice_shows_only_while_the_reminder_waits(
        open_run: Option<u32>,
        jobs: Vec<InterruptedJob>,
    ) -> usize {
        let work = RestoredWork {
            jobs,
            ..RestoredWork::default()
        };
        let mut app = reopened(open_run, work, ResumeInterrupted::Auto);
        resumed_notices(&mut app)
    }

    #[test_case(true, None => false; "legacy_suppression_after_a_recovery")]
    #[test_case(true, Some(WAKES_SUPPRESSED_STOP_REQUESTED) => true; "user_stop_after_a_recovery")]
    #[test_case(false, None => true; "legacy_suppression_without_a_recovery")]
    fn a_recovered_result_resumes_only_legacy_suppression(
        recovered: bool,
        reason: Option<&str>,
    ) -> bool {
        let mut app = test_app();
        app.automatic_wakes_suppressed = true;
        app.wakes_suppressed_reason = reason.map(str::to_owned);
        let work = RestoredWork {
            recovered: recovered
                .then(|| SHELL_TASK.to_owned())
                .into_iter()
                .collect(),
            ..RestoredWork::default()
        };
        app.restore_interruption(work, Vec::new(), ResumeInterrupted::Off, MAX_AGE_HOURS);
        app.automatic_wakes_suppressed
    }

    #[test_case(true, Some(WAKES_SUPPRESSED_RUNTIME_FAILED) => (false, None); "runtime_failure_ends_with_its_runtime")]
    #[test_case(true, Some(WAKES_SUPPRESSED_STOP_REQUESTED) => (true, Some(WAKES_SUPPRESSED_STOP_REQUESTED.to_owned())); "user_stop_stays")]
    #[test_case(true, None => (true, None); "legacy_suppression_stays")]
    #[test_case(false, None => (false, None); "not_suppressed")]
    fn a_load_keeps_suppression_by_its_reason(
        suppressed: bool,
        reason: Option<&str>,
    ) -> (bool, Option<String>) {
        let meta = SessionMeta {
            automatic_wakes_suppressed: suppressed,
            wakes_suppressed_reason: reason.map(str::to_owned),
            ..SessionMeta::default()
        };
        restored_wake_suppression(&meta)
    }

    #[test]
    fn a_user_stop_outranks_a_runtime_failure() {
        let mut app = test_app();
        app.suppress_background_wakes(WAKES_SUPPRESSED_RUNTIME_FAILED);
        app.suppress_background_wakes(WAKES_SUPPRESSED_STOP_REQUESTED);
        app.suppress_background_wakes(WAKES_SUPPRESSED_RUNTIME_FAILED);
        assert_eq!(
            app.wakes_suppressed_reason.as_deref(),
            Some(WAKES_SUPPRESSED_STOP_REQUESTED)
        );
        app.rearm_background();
        assert_eq!(app.wakes_suppressed_reason, None);
    }

    #[test_case(true => false; "a_shutdown_cancel")]
    #[test_case(false => true; "a_user_cancel")]
    fn only_a_cancel_the_user_asked_for_holds_wakes(shutting_down: bool) -> bool {
        let mut app = streaming_app();
        app.open_run(false);
        if shutting_down {
            app.prepare_shutdown();
        }
        app.update(agent_msg(AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason: DoneReason::Cancelled,
        }));
        app.automatic_wakes_suppressed
    }

    fn reopened_finding(app: &App) -> Option<Interruption> {
        Interruption::new(
            RestoredWork::default(),
            Vec::new(),
            app.state.session.meta.open_run.as_ref(),
            app.state.session.updated_at,
        )
    }

    fn done() -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason: DoneReason::EndTurn,
        }
    }

    #[test]
    fn a_run_that_ends_is_written_as_settled() {
        let mut app = streaming_app();
        app.open_run(false);
        let revision = app.state.session.revision();

        app.update(agent_msg(done()));

        assert!(
            app.state.session.revision() > revision,
            "{SETTLE_UNWRITTEN}"
        );
        assert!(reopened_finding(&app).is_none(), "{FINISHED_RESTORES}");
    }

    #[test_case(false => false; "an_idle_session")]
    #[test_case(true => true; "a_replacement_run")]
    fn a_cancelled_run_settles_unless_a_replacement_owns_the_record(replaced: bool) -> bool {
        let mut app = streaming_app();
        app.open_run(false);
        app.begin_main_cancel(true, true);
        if replaced {
            app.replacement_item = Some(QueueItemId::new());
        }

        app.update(agent_msg(done()));

        app.state.session.meta.open_run.is_some()
    }

    #[test]
    fn a_shutdown_mark_is_written_and_restores_as_a_shutdown() {
        let mut app = streaming_app();
        app.open_run(false);
        let revision = app.state.session.revision();

        app.prepare_shutdown();

        assert!(
            app.state.session.revision() > revision,
            "{SETTLE_UNWRITTEN}"
        );
        assert_eq!(
            reopened_finding(&app).map(|finding| finding.cause),
            Some(StopCause::Shutdown)
        );
    }

    #[test_case(false; "one_item")]
    #[test_case(true; "a_batch")]
    fn a_run_the_queue_starts_is_open(batch: bool) {
        let mut app = test_app();
        app.run_id = 1;
        let id = QueueItemId::new();
        let event = if batch {
            AgentEvent::QueueBatchConsumed {
                items: vec![QueueConsumedItem {
                    id,
                    message_id: None,
                    text: QUEUED_PROMPT.into(),
                    images: Vec::new(),
                }],
            }
        } else {
            AgentEvent::QueueItemConsumed {
                id,
                message_id: None,
                text: QUEUED_PROMPT.into(),
                images: Vec::new(),
                replaced: false,
            }
        };
        start_queued_run(&mut app, 1);

        app.update(agent_msg(event));

        assert!(
            app.state.session.meta.open_run.is_some(),
            "{QUEUED_RUN_OPENS}"
        );
    }

    /// The reopened tab and the session share the claim another tab's resume takes.
    fn shared_claim(app: &mut App) -> RestoredInterruption {
        let restored = RestoredInterruption::default();
        let interruption = app.interrupted.clone().expect("the work awaits a resume");
        restored.reopen(Reopened::Awaiting, interruption);
        app.session_reminder = Some(restored.clone());
        restored
    }

    #[test_case(false => true; "this_tab_resumes")]
    #[test_case(true => false; "another_tab_resumed_first")]
    fn continue_starts_the_cut_off_turn_unless_another_tab_resumed_it(
        resumed_elsewhere: bool,
    ) -> bool {
        let mut app = reopened(Some(0), RestoredWork::default(), ResumeInterrupted::Ask);
        let restored = shared_claim(&mut app);
        if resumed_elsewhere {
            restored.resume().unwrap();
        }

        let started = !app.resume_interrupted().is_empty();

        assert!(app.interrupted.is_none(), "{ONE_RESUME}");
        assert_eq!(
            restored.resume_offer(),
            ResumeOffer::Resumed,
            "{ONE_RESUME}"
        );
        started
    }

    #[test]
    fn a_tab_drops_its_resume_once_another_tab_resumed_the_work() {
        let work = RestoredWork {
            jobs: vec![main_task()],
            ..RestoredWork::default()
        };
        let mut app = reopened(None, work, ResumeInterrupted::Ask);
        let restored = shared_claim(&mut app);
        let unclaimed = app.sync_interrupted();

        restored.resume().unwrap();

        assert!(!unclaimed, "{OFFER_DROPPED}");
        assert!(app.sync_interrupted(), "{OFFER_DROPPED}");
        assert!(app.interrupted.is_none(), "{OFFER_DROPPED}");
        assert_eq!(resumed_notices(&mut app), 1, "{OFFER_DROPPED}");
        assert!(app.resume_interrupted().is_empty(), "{ONE_RESUME}");
    }

    #[test_case(true, false => 1; "a_resume_that_waits_on_tasks")]
    #[test_case(true, true => 0; "a_resume_that_starts_the_turn")]
    #[test_case(false, false => 0; "a_new_turn")]
    fn a_remote_tab_drops_its_resume_once_a_run_starts_on_its_host(
        resumed: bool,
        at_once: bool,
    ) -> usize {
        let mut app = test_app();
        app.remote_resume = Some(ReopenedView {
            summary: MAIN_TASK.into(),
            reopened: Some(Reopened::Awaiting),
            at_once,
            chats: Vec::new(),
        });

        app.open_run(resumed);

        assert!(app.remote_resume.is_none(), "{REMOTE_OFFER_ENDED}");
        resumed_notices(&mut app)
    }

    #[test]
    fn a_tab_drops_its_resume_unannounced_once_a_run_started_elsewhere() {
        let work = RestoredWork {
            jobs: vec![main_task()],
            ..RestoredWork::default()
        };
        let mut app = reopened(None, work, ResumeInterrupted::Ask);
        let restored = shared_claim(&mut app);

        restored.supersede();

        assert!(app.sync_interrupted(), "{OFFER_ENDED}");
        assert!(app.interrupted.is_none(), "{OFFER_ENDED}");
        assert_eq!(resumed_notices(&mut app), 0, "{OFFER_ENDED}");
        assert!(app.resume_interrupted().is_empty(), "{OFFER_ENDED}");
    }
}
