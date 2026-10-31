//! A `code` run a crash cut off. Loading its session answers its call, and the session's next
//! process picks it back up from its journal and mails the result to the session as a report.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::script_runs::{ScriptRunStatus, ScriptSurface};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use tracing::{info, warn};

use super::gateway;
use crate::mailbox::SessionMailbox;
use crate::restart::{DanglingCall, InterruptedCodeRun, RestoredWork};
use crate::script_journal::load_journal;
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
}

/// The `code` runs `session` left running, as its load finds them. A run that names no call, or
/// whose call `skipped` names, is finished as interrupted and left out. One whose journal cannot be
/// read, or whose deadline passed, is finished as interrupted and listed refused.
pub fn interrupted_runs(
    database: &SessionDatabase,
    session: CaudraId,
    skipped: &HashSet<&str>,
) -> Result<Vec<InterruptedCodeRun>, SessionError> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        });
    let mut found = Vec::new();
    for row in database.running_script_runs(session)? {
        if row.surface != ScriptSurface::Code {
            continue;
        }
        let Some(call_id) = row
            .tool_use_id
            .filter(|call| !skipped.contains(call.as_str()))
        else {
            finish(database, &row.run_id, INTERRUPTED_DETAIL)?;
            continue;
        };
        let refused = match load_journal(database, &row.run_id) {
            Ok(journal)
                if journal
                    .start()
                    .deadline_unix_ms
                    .is_some_and(|at| at < now_ms) =>
            {
                Some(DEADLINE_PASSED.to_owned())
            }
            Ok(_) => None,
            Err(error) => Some(error.to_string()),
        };
        if let Some(why) = &refused {
            finish(
                database,
                &row.run_id,
                &format!("{INTERRUPTED_DETAIL}, and {why}"),
            )?;
        }
        found.push(InterruptedCodeRun {
            call_id,
            run_id: row.run_id,
            refused,
        });
    }
    Ok(found)
}

/// What a load does with the `code` runs `work` found: the runs a call of the main transcript left
/// open, `dangling`, with its snippet resume, and the ids of the rest, which nothing resumes.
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
            }),
            None => abandoned.push(run.run_id.clone()),
        }
    }
    (resumes, abandoned)
}

/// Resumes `resume` under `ctx`, then mails what it came to to `session` as a report. A run the
/// runner refused before it opened its journal is finished here, so no later load finds it.
pub async fn resume(ctx: &ToolContext, state_dir: StateDir, session: CaudraId, resume: CodeResume) {
    let CodeResume {
        call_id,
        run_id,
        code,
    } = resume;
    let output = gateway::resume(ctx, state_dir.clone(), run_id.clone(), code).await;
    let reason = output
        .outcome
        .describe()
        .unwrap_or_else(|| INTERRUPTED_DETAIL.to_owned());
    finish_running(
        state_dir,
        vec![run_id.clone()],
        format!("{INTERRUPTED_DETAIL}, and {reason}"),
    )
    .await;
    let report = format!(
        "The `code` call `{call_id}` that Caudra stopped resumed from its journal.\n\n{}",
        output.model_text()
    );
    match SessionMailbox::notify(session, report, true) {
        Ok(()) => info!(%run_id, %call_id, "interrupted code run resumed"),
        Err(error) => {
            warn!(%run_id, %call_id, %error, "the resumed code run's report found no live session")
        }
    }
}

/// Finishes `run_ids` as interrupted, for a session that does not resume them.
pub async fn abandon(state_dir: StateDir, run_ids: Vec<String>) {
    finish_running(state_dir, run_ids, INTERRUPTED_DETAIL.to_owned()).await;
}

/// Finishes those of `run_ids` still running, so no later load finds them.
async fn finish_running(state_dir: StateDir, run_ids: Vec<String>, detail: String) {
    if run_ids.is_empty() {
        return;
    }
    let finished = smol::unblock(move || -> Result<(), SessionError> {
        let database = SessionDatabase::open(&state_dir)?;
        for run_id in &run_ids {
            if database
                .load_script_run(run_id)?
                .is_some_and(|row| row.status == ScriptRunStatus::Running)
            {
                finish(&database, run_id, &detail)?;
            }
        }
        Ok(())
    })
    .await;
    if let Err(error) = finished {
        warn!(%error, "could not finish the code runs nothing resumes");
    }
}

fn finish(database: &SessionDatabase, run_id: &str, detail: &str) -> Result<(), SessionError> {
    database.finish_script_run(run_id, ScriptRunStatus::Terminated, Some(detail), None)
}

#[cfg(test)]
mod tests {
    use caudra_storage::script_runs::ScriptRunStart;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_js_runtime::{StartRecord, Surface};

    use super::*;
    use crate::StoredSession;
    use crate::restart::interrupted_call_result;
    use crate::script_journal::StoredJournal;

    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const RUN: &str = "run-1";
    const CALL: &str = "call-1";
    const TASK_CALL: &str = "call-in-a-task";
    const SNIPPET: &str = "return 1;";
    const NOT_A_START_RECORD: &str = "{}";
    const PAST_DEADLINE_MS: u64 = 1;
    const UNREADABLE: &str = "could not be read";

    struct Stored {
        _temp: TempDir,
        state_dir: StateDir,
        database: SessionDatabase,
        session: CaudraId,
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
            let start = StartRecord {
                surface: Surface::Code,
                seed: 0,
                start_unix_ms: 0,
                deadline_unix_ms,
                fingerprint: String::new(),
                source: String::new(),
                store: None,
            };
            StoredJournal::begin(
                SessionDatabase::open(&self.state_dir).unwrap(),
                RUN.to_owned(),
                self.session,
                None,
                call.map(str::to_owned),
                start,
            )
            .unwrap();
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

    #[test]
    fn a_run_its_call_left_open_is_found_once() {
        let stored = Stored::new();
        stored.begin(Some(CALL), None);
        let found = stored.load(&[]);
        assert_eq!(
            found,
            [InterruptedCodeRun {
                call_id: CALL.to_owned(),
                run_id: RUN.to_owned(),
                refused: None,
            }]
        );
        finish(&stored.database, RUN, INTERRUPTED_DETAIL).unwrap();
        assert!(stored.load(&[]).is_empty());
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
            }],
            ..RestoredWork::default()
        };
        let (resumes, abandoned) = plan(&work, &[call]);
        assert_eq!((resumes.len(), abandoned.len()), (resumed, 1 - resumed));
    }
}
