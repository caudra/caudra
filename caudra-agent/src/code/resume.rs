//! A `code` run a crash cut off. Loading its session answers its call, and the session's next
//! process picks it back up from its journal and mails the result to the session as a report. The
//! report stays owed in the database until the session has it, so a load delivers one that a
//! crash or a closed session kept back.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::script_runs::{ScriptRunEnd, ScriptRunRow, ScriptRunStatus, ScriptSurface};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use tracing::{info, warn};
use workcell_js_runtime::StartRecord;
#[cfg(test)]
use workcell_js_runtime::Surface;

use super::gateway;
use super::js::started_store;
use crate::ToolDoneEvent;
use crate::agent::tool_dispatch::screen_result;
use crate::decisions::Destination;
use crate::mailbox::SessionMailbox;
use crate::restart::{DanglingCall, InterruptedCodeRun, OwedCodeReport, RestoredWork, RunDeadline};
#[cfg(test)]
use crate::script_journal::StoredJournal;
use crate::script_journal::{load_journal, start_record};
use crate::tools::native::code::CODE_FIELD;
use crate::tools::{CODE_TOOL_NAME, ToolContext};

/// What the row of a run nothing resumed says.
pub const INTERRUPTED_DETAIL: &str = "interrupted: Caudra stopped while it ran";
pub const DEADLINE_PASSED: &str = "its deadline passed while Caudra was stopped";

/// A run a resume picks back up, with the snippet its call was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeResume {
    pub call_id: String,
    pub run_id: String,
    pub code: String,
    pub deadline: Option<RunDeadline>,
}

/// The `code` runs `session` left running, as its load finds them. A run that names no call, or
/// whose call `skipped` names, is finished as interrupted and left out. One whose journal cannot be
/// read, or whose deadline passed, is finished as interrupted and listed refused.
pub fn interrupted_runs(
    database: &SessionDatabase,
    session: SessionId,
    skipped: &HashSet<&str>,
) -> Result<Vec<InterruptedCodeRun>, SessionError> {
    let mut found = Vec::new();
    for row in database.running_script_runs(session)? {
        if row.surface != ScriptSurface::Code {
            continue;
        }
        let Some(call_id) = row
            .tool_use_id
            .clone()
            .filter(|call| !skipped.contains(call.as_str()))
        else {
            finish(database, &row, INTERRUPTED_DETAIL)?;
            continue;
        };
        let (deadline, refused) = match load_journal(database, &row.run_id) {
            Ok(journal) => {
                let deadline = run_deadline(journal.start());
                let passed = deadline
                    .as_ref()
                    .is_some_and(|deadline| deadline.remaining().is_zero());
                (deadline, passed.then(|| DEADLINE_PASSED.to_owned()))
            }
            Err(error) => (None, Some(error.to_string())),
        };
        if let Some(why) = &refused {
            finish(database, &row, &format!("{INTERRUPTED_DETAIL}, and {why}"))?;
        }
        found.push(InterruptedCodeRun {
            call_id,
            run_id: row.run_id,
            refused,
            deadline,
        });
    }
    Ok(found)
}

/// When the `timeoutSec` of the run that `start` began ends it.
fn run_deadline(start: &StartRecord) -> Option<RunDeadline> {
    let at = Duration::from_millis(start.deadline_unix_ms?);
    Some(RunDeadline {
        timeout: at.saturating_sub(Duration::from_millis(start.start_unix_ms)),
        at: UNIX_EPOCH.checked_add(at)?,
    })
}

/// Splits the `code` runs `work` found into the runs to resume, each a call of the main transcript
/// left open in `dangling` with its snippet, and the ids of the rest, which nothing resumes.
pub fn plan(work: &RestoredWork, dangling: &[DanglingCall]) -> (Vec<CodeResume>, Vec<String>) {
    let mut resumes = Vec::new();
    let mut abandoned = Vec::new();
    for run in work.code_runs.iter().filter(|run| run.refused.is_none()) {
        let code = dangling
            .iter()
            .find(|call| call.call_id == run.call_id && call.tool == CODE_TOOL_NAME)
            .and_then(|call| call.input.get(CODE_FIELD)?.as_str());
        match code {
            Some(code) => resumes.push(CodeResume {
                call_id: run.call_id.clone(),
                run_id: run.run_id.clone(),
                code: code.to_owned(),
                deadline: run.deadline.clone(),
            }),
            None => abandoned.push(run.run_id.clone()),
        }
    }
    (resumes, abandoned)
}

/// The reports resumed runs of `session` still owe it, as a load finds them: one a crash or a
/// closed session kept from reaching it. A run that ended before its report was written owes one
/// that says only its status.
pub fn owed_reports(
    database: &SessionDatabase,
    session: SessionId,
) -> Result<Vec<OwedCodeReport>, SessionError> {
    Ok(database
        .owed_script_reports(session)?
        .into_iter()
        .map(|owed| OwedCodeReport {
            report: owed.report.unwrap_or_else(|| unreported(&owed.run)),
            run_id: owed.run.run_id,
        })
        .collect())
}

/// Mails each of `reports` to `session`, once, as a resume would have.
pub async fn redeliver(state_dir: StateDir, session: SessionId, reports: Vec<OwedCodeReport>) {
    for OwedCodeReport { run_id, report } in reports {
        deliver(state_dir.clone(), session, run_id, report).await;
    }
}

/// Resumes `resume` under `ctx`, then mails what it came to to `session` as a report. The run owes
/// the report from before it starts until the session has it, so a crash or a closed session in
/// between leaves it to the next load. What strangers wrote may have reached the run, so its result
/// is screened before the report is written, as tool dispatch screens a `code` result. A run the
/// runner refused before it opened its journal is finished here, so no later load finds it.
pub async fn resume(
    ctx: &ToolContext,
    state_dir: StateDir,
    session: SessionId,
    resume: CodeResume,
) {
    let CodeResume {
        call_id,
        run_id,
        code,
        deadline,
    } = resume;
    let owed = {
        let (state_dir, run_id) = (state_dir.clone(), run_id.clone());
        smol::unblock(move || SessionDatabase::open(&state_dir)?.owe_script_report(&run_id)).await
    };
    if let Err(error) = owed {
        warn!(%run_id, %error, "could not record the report a resumed code run owes");
    }
    let output = gateway::resume(
        ctx,
        state_dir.clone(),
        run_id.clone(),
        code,
        deadline.as_ref(),
    )
    .await;
    let reason = output
        .outcome
        .describe()
        .unwrap_or_else(|| INTERRUPTED_DETAIL.to_owned());
    let mut done = ToolDoneEvent::success(
        call_id.clone(),
        Arc::from(CODE_TOOL_NAME),
        output.model_text(),
    );
    if output.external {
        screen_result(&mut done, CODE_TOOL_NAME, Destination::Report, ctx).await;
    }
    let report = format!(
        "{}\n\n{}",
        resumed_headline(&call_id),
        done.composed_model_output()
    );
    let kept = {
        let (state_dir, run_id, report) = (state_dir.clone(), run_id.clone(), report.clone());
        let detail = format!("{INTERRUPTED_DETAIL}, and {reason}");
        smol::unblock(move || -> Result<(), SessionError> {
            let database = SessionDatabase::open(&state_dir)?;
            let store = database
                .load_script_run(&run_id)?
                .as_ref()
                .and_then(start_store);
            let end = ScriptRunEnd {
                status: ScriptRunStatus::Terminated,
                detail: Some(&detail),
                end_store: store.as_deref(),
            };
            database.finish_script_run_reporting(&run_id, &report, &end)
        })
        .await
    };
    if let Err(error) = kept {
        warn!(%run_id, %error, "could not keep the report of a resumed code run");
    }
    info!(%run_id, %call_id, "interrupted code run resumed");
    deliver(state_dir, session, run_id, report).await;
}

/// Finishes `run_ids` as interrupted, for a session that does not resume them.
pub async fn abandon(state_dir: StateDir, run_ids: Vec<String>) {
    finish_running(state_dir, run_ids, INTERRUPTED_DETAIL.to_owned()).await;
}

/// Mails `report` to `session` and settles what run `run_id` owed. A session that is not live
/// leaves it owed for its next load.
async fn deliver(state_dir: StateDir, session: SessionId, run_id: String, report: String) {
    if let Err(error) = SessionMailbox::notify(session, report, true) {
        warn!(%run_id, %error, "a resumed code run's report found no live session; its next load delivers it");
        return;
    }
    let delivered = {
        let run_id = run_id.clone();
        smol::unblock(move || SessionDatabase::open(&state_dir)?.delivered_script_report(&run_id))
            .await
    };
    if let Err(error) = delivered {
        warn!(%run_id, %error, "could not record that a resumed code run's report was delivered");
    }
}

fn resumed_headline(call_id: &str) -> String {
    format!("The `code` call `{call_id}` that Caudra stopped resumed from its journal.")
}

/// The report of a resumed run that ended before its report was written. It leaves out what the run
/// returned or threw, which nothing screened.
fn unreported(run: &ScriptRunRow) -> String {
    let call = run.tool_use_id.as_deref().unwrap_or_default();
    format!(
        "{} Caudra stopped again before it checked and reported the result, so only the run's status is known: {}. Its calls may have taken effect, so check before repeating one.",
        resumed_headline(call),
        run.status.as_str()
    )
}

/// Finishes those of `run_ids` still running, so no later load finds them.
async fn finish_running(state_dir: StateDir, run_ids: Vec<String>, detail: String) {
    if run_ids.is_empty() {
        return;
    }
    let finished = smol::unblock(move || -> Result<(), SessionError> {
        let database = SessionDatabase::open(&state_dir)?;
        for run_id in &run_ids {
            if let Some(row) = database
                .load_script_run(run_id)?
                .filter(|row| row.status == ScriptRunStatus::Running)
            {
                finish(&database, &row, &detail)?;
            }
        }
        Ok(())
    })
    .await;
    if let Err(error) = finished {
        warn!(%error, "could not finish the code runs nothing resumes");
    }
}

/// Finishes `row` as interrupted. It hands on the store it started from, as any run that did not
/// return does, so the next run of its conversation starts where it did.
fn finish(
    database: &SessionDatabase,
    row: &ScriptRunRow,
    detail: &str,
) -> Result<(), SessionError> {
    database.finish_script_run(
        &row.run_id,
        ScriptRunStatus::Terminated,
        Some(detail),
        start_store(row).as_deref(),
    )
}

/// The store `row` started from, `None` when its start record cannot be read.
fn start_store(row: &ScriptRunRow) -> Option<String> {
    started_store(&start_record(row).ok()?)
}

/// Records `code` run `run_id` of `session` as running for the call `call`, with the deadline
/// `deadline_unix_ms`, as a run a crash cut off leaves its journal.
#[cfg(test)]
pub(crate) fn begin_test_run(
    state_dir: &StateDir,
    session: SessionId,
    run_id: &str,
    call: Option<&str>,
    deadline_unix_ms: Option<u64>,
) {
    let start = StartRecord {
        surface: Surface::Code,
        seed: 0,
        start_unix_ms: 0,
        deadline_unix_ms,
        fingerprint: String::new(),
        source: String::new(),
        inputs: None,
        call_budget: None,
    };
    StoredJournal::begin(
        SessionDatabase::open(state_dir).unwrap(),
        run_id.to_owned(),
        session,
        None,
        call.map(str::to_owned),
        start,
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use caudra_storage::script_runs::ScriptRunStart;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StoredSession;
    use crate::restart::interrupted_call_result;

    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const RUN: &str = "run-1";
    const CALL: &str = "call-1";
    const TASK_CALL: &str = "call-in-a-task";
    const SNIPPET: &str = "return 1;";
    const NOT_A_START_RECORD: &str = "{}";
    const PAST_DEADLINE_MS: u64 = 1;
    /// 1 January 3000.
    const FUTURE_DEADLINE_MS: u64 = 32_503_680_000_000;
    const UNREADABLE: &str = "could not be read";
    const REPORT: &str = "the resumed run returned 1";
    const RESULT: &str = "[1,2]";

    struct Stored {
        _temp: TempDir,
        state_dir: StateDir,
        database: SessionDatabase,
        session: SessionId,
    }

    impl Stored {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let state_dir = StateDir::from_path(temp.path().to_path_buf());
            let mut session = StoredSession::new(MODEL, CWD);
            session.save(&state_dir).unwrap();
            Self {
                database: SessionDatabase::open(&state_dir).unwrap(),
                _temp: temp,
                state_dir,
                session: session.id,
            }
        }

        fn begin(&self, call: Option<&str>, deadline_unix_ms: Option<u64>) {
            begin_test_run(&self.state_dir, self.session, RUN, call, deadline_unix_ms);
        }

        fn load(&self, skipped: &[&str]) -> Vec<InterruptedCodeRun> {
            let skipped = skipped.iter().copied().collect();
            interrupted_runs(&self.database, self.session, &skipped).unwrap()
        }

        fn running(&self) -> usize {
            self.database
                .running_script_runs(self.session)
                .unwrap()
                .len()
        }
    }

    fn dangling(call: &str, input: Value) -> DanglingCall {
        DanglingCall {
            call_id: call.to_owned(),
            tool: CODE_TOOL_NAME.to_owned(),
            input,
        }
    }

    /// The run is found with the deadline its journal recorded, its start at the epoch.
    #[test]
    fn a_run_its_call_left_open_is_found_once() {
        let stored = Stored::new();
        stored.begin(Some(CALL), Some(FUTURE_DEADLINE_MS));
        let found = stored.load(&[]);
        let deadline = Duration::from_millis(FUTURE_DEADLINE_MS);
        assert_eq!(
            found,
            [InterruptedCodeRun {
                call_id: CALL.to_owned(),
                run_id: RUN.to_owned(),
                refused: None,
                deadline: Some(RunDeadline {
                    timeout: deadline,
                    at: UNIX_EPOCH + deadline,
                }),
            }]
        );
        let row = stored.database.load_script_run(RUN).unwrap().unwrap();
        finish(&stored.database, &row, INTERRUPTED_DETAIL).unwrap();
        assert!(stored.load(&[]).is_empty());
    }

    /// Finishes the run as a resume does, with its report written or before, then loads its
    /// session twice, delivering what each load finds owed: the reports the session received.
    fn reload_twice(stored: &Stored, report: Option<&str>) -> Vec<String> {
        stored.begin(Some(CALL), None);
        stored.database.owe_script_report(RUN).unwrap();
        match report {
            Some(report) => {
                let end = ScriptRunEnd {
                    status: ScriptRunStatus::Terminated,
                    detail: Some(INTERRUPTED_DETAIL),
                    end_store: None,
                };
                stored
                    .database
                    .finish_script_run_reporting(RUN, report, &end)
                    .unwrap();
            }
            None => stored
                .database
                .finish_script_run(RUN, ScriptRunStatus::Fulfilled, Some(RESULT), None)
                .unwrap(),
        }
        let mailbox = SessionMailbox::register(stored.session);
        for _ in 0..2 {
            let owed = owed_reports(&stored.database, stored.session).unwrap();
            smol::block_on(redeliver(stored.state_dir.clone(), stored.session, owed));
        }
        mailbox
            .drain()
            .iter()
            .filter_map(|report| report.first_text_content().map(str::to_owned))
            .collect()
    }

    /// A crash after a resumed run finished, before its report reached the session, leaves the
    /// report to the next load, which delivers it once.
    #[test_case(Some(REPORT), REPORT ; "its_report_written")]
    #[test_case(None, ScriptRunStatus::Fulfilled.as_str() ; "before_its_report_was_written")]
    fn a_report_a_crash_kept_back_reaches_the_next_load_once(report: Option<&str>, expected: &str) {
        let stored = Stored::new();
        let reports = reload_twice(&stored, report);
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].contains(expected), "{reports:?}");
        assert!(!reports[0].contains(RESULT), "{reports:?}");
    }

    #[test]
    fn a_report_stays_owed_until_its_session_is_live() {
        let stored = Stored::new();
        stored.begin(Some(CALL), None);
        stored.database.owe_script_report(RUN).unwrap();
        stored
            .database
            .finish_script_run(RUN, ScriptRunStatus::Fulfilled, Some(RESULT), None)
            .unwrap();
        let owed = owed_reports(&stored.database, stored.session).unwrap();
        smol::block_on(redeliver(stored.state_dir.clone(), stored.session, owed));
        assert_eq!(
            owed_reports(&stored.database, stored.session)
                .unwrap()
                .len(),
            1
        );
    }

    /// A run with no call of the main transcript to answer is finished, and nothing lists it.
    #[test_case(None, &[] ; "a_run_that_names_no_call")]
    #[test_case(Some(TASK_CALL), &[TASK_CALL] ; "a_run_inside_an_interrupted_task")]
    fn a_run_nothing_answers_is_finished_unlisted(call: Option<&str>, skipped: &[&str]) {
        let stored = Stored::new();
        stored.begin(call, None);
        assert!(stored.load(skipped).is_empty());
        assert_eq!(stored.running(), 0);
    }

    /// A run that cannot resume is finished at once, and its call says why it was not run again.
    #[test]
    fn a_run_past_its_deadline_is_refused_and_its_call_says_why() {
        let stored = Stored::new();
        stored.begin(Some(CALL), Some(PAST_DEADLINE_MS));
        let found = stored.load(&[]);
        assert_eq!(found[0].refused.as_deref(), Some(DEADLINE_PASSED));
        assert_eq!(stored.running(), 0);
        let work = RestoredWork {
            code_runs: found,
            ..RestoredWork::default()
        };
        let result = interrupted_call_result(CALL, &work);
        assert!(result.contains(DEADLINE_PASSED), "{result}");
        assert!(
            plan(&work, &[dangling(CALL, json!({(CODE_FIELD): SNIPPET}))])
                .0
                .is_empty()
        );
    }

    #[test]
    fn a_run_whose_journal_cannot_be_read_is_refused() {
        let stored = Stored::new();
        stored
            .database
            .insert_script_run(&ScriptRunStart {
                run_id: RUN.to_owned(),
                session_id: stored.session,
                surface: ScriptSurface::Code,
                owner: None,
                start: NOT_A_START_RECORD.to_owned(),
                tool_use_id: Some(CALL.to_owned()),
            })
            .unwrap();
        let found = stored.load(&[]);
        let refused = found[0].refused.as_deref().unwrap_or_default();
        assert!(refused.contains(UNREADABLE), "{refused}");
        assert_eq!(stored.running(), 0);
    }

    /// Only an open `code` call with its snippet resumes its run. The rest are abandoned.
    #[test_case(dangling(CALL, json!({(CODE_FIELD): SNIPPET})), 1 ; "an_open_call_with_its_snippet")]
    #[test_case(dangling(TASK_CALL, json!({(CODE_FIELD): SNIPPET})), 0 ; "another_call")]
    #[test_case(dangling(CALL, json!({})), 0 ; "a_call_without_a_snippet")]
    fn only_an_open_call_with_its_snippet_resumes(call: DanglingCall, resumed: usize) {
        let work = RestoredWork {
            code_runs: vec![InterruptedCodeRun {
                call_id: CALL.to_owned(),
                run_id: RUN.to_owned(),
                refused: None,
                deadline: None,
            }],
            ..RestoredWork::default()
        };
        let (resumes, abandoned) = plan(&work, &[call]);
        assert_eq!((resumes.len(), abandoned.len()), (resumed, 1 - resumed));
    }
}
