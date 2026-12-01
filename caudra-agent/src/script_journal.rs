//! Keeps a [`DurableRun`](workcell_js_runtime::DurableRun)'s journal in
//! caudra.db, so a JavaScript run survives a crash. Every write commits before
//! it returns, which is the write-ahead order [`JournalSink`] asks for: a call
//! is on disk before anything dispatches it.

use caudra_storage::id::SessionId;
use caudra_storage::script_runs::{
    ScriptCall, ScriptRunRow, ScriptRunStart, ScriptRunStatus, ScriptSettlement, ScriptSurface,
};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use workcell_js_runtime::{
    CallId, CallState, Ending, Entry, Journal, JournalError, JournalSink, Settlement, StartRecord,
    Surface,
};

#[derive(Debug, thiserror::Error)]
pub enum ScriptJournalError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error("the stored journal is invalid: {0}")]
    Journal(#[from] JournalError),
    #[error("no script run {0} is stored")]
    Missing(String),
    #[error("the start record of script run {run_id} could not be read or written: {source}")]
    StartRecord {
        run_id: String,
        source: serde_json::Error,
    },
}

/// The rows of one script run, written through its own connection.
pub struct StoredJournal {
    database: SessionDatabase,
    run_id: String,
}

impl StoredJournal {
    /// Records a new run of `session_id`, for `owner` (an automation) and the
    /// tool call `tool_use_id` when there are, and returns its empty journal.
    pub fn begin(
        database: SessionDatabase,
        run_id: String,
        session_id: SessionId,
        owner: Option<String>,
        tool_use_id: Option<String>,
        start: StartRecord,
    ) -> Result<(Self, Journal), ScriptJournalError> {
        let encoded =
            serde_json::to_string(&start).map_err(|source| ScriptJournalError::StartRecord {
                run_id: run_id.clone(),
                source,
            })?;
        database.insert_script_run(&ScriptRunStart {
            run_id: run_id.clone(),
            session_id,
            surface: stored_surface(start.surface),
            owner,
            start: encoded,
            tool_use_id,
        })?;
        Ok((Self { database, run_id }, Journal::new(start)))
    }

    /// Loads a stored run's journal to resume it.
    pub fn resume(
        database: SessionDatabase,
        run_id: String,
    ) -> Result<(Self, Journal), ScriptJournalError> {
        let journal = load_journal(&database, &run_id)?;
        Ok((Self { database, run_id }, journal))
    }

    /// [`JournalSink::settled`], with the references the run's agent had been shown by then
    /// that the run did not start with and no earlier settlement recorded.
    pub fn settled_reading(
        &mut self,
        call: CallId,
        settlement: &Settlement,
        read: Vec<String>,
    ) -> Result<(), SessionError> {
        self.database.settle_script_call(
            &self.run_id,
            call.0,
            &ScriptSettlement {
                seq: settlement.seq,
                ok: settlement.ok,
                result: settlement.result.clone(),
                at_unix_micros: settlement.at_unix_micros,
                read,
            },
        )
    }

    /// The references the run's settled calls recorded as shown, in the order they settled.
    pub fn read(&self) -> Result<Vec<String>, SessionError> {
        let mut settled: Vec<ScriptSettlement> = self
            .database
            .load_script_calls(&self.run_id)?
            .into_iter()
            .filter_map(|call| call.settlement)
            .collect();
        settled.sort_by_key(|settlement| settlement.seq);
        Ok(settled
            .into_iter()
            .flat_map(|settlement| settlement.read)
            .collect())
    }

    /// [`JournalSink::finish`], keeping `end_store` as the store the run
    /// ended on, which the next run of its conversation starts from.
    pub fn finish_with_store(
        &mut self,
        ending: &Ending,
        end_store: Option<&str>,
    ) -> Result<(), SessionError> {
        let (status, detail) = match ending {
            Ending::Fulfilled(json) => (ScriptRunStatus::Fulfilled, json.clone()),
            Ending::Rejected(message) => (ScriptRunStatus::Rejected, Some(message.clone())),
            Ending::Terminated(termination) => (
                ScriptRunStatus::Terminated,
                Some(format!("{termination:?}")),
            ),
            Ending::Failed(message) => (ScriptRunStatus::Failed, Some(message.clone())),
        };
        self.database
            .finish_script_run(&self.run_id, status, detail.as_deref(), end_store)
    }
}

impl JournalSink for StoredJournal {
    type Error = SessionError;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), SessionError> {
        let calls: Vec<ScriptCall> = calls
            .iter()
            .map(|(call, entry)| ScriptCall {
                call_id: call.0,
                name: entry.name.clone(),
                request: entry.request.clone(),
                replay_safe: entry.replay_safe,
                charged: entry.charged,
                handle: None,
                settlement: None,
            })
            .collect();
        self.database.issue_script_calls(&self.run_id, &calls)
    }

    fn started(&mut self, call: CallId, handle: &str) -> Result<(), SessionError> {
        self.database
            .start_script_call(&self.run_id, call.0, handle)
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), SessionError> {
        self.settled_reading(call, settlement, Vec::new())
    }

    fn finish(&mut self, ending: &Ending) -> Result<(), SessionError> {
        self.finish_with_store(ending, None)
    }
}

/// The stored journal of run `run_id`, as a resume replays it.
pub fn load_journal(
    database: &SessionDatabase,
    run_id: &str,
) -> Result<Journal, ScriptJournalError> {
    let row = database
        .load_script_run(run_id)?
        .ok_or_else(|| ScriptJournalError::Missing(run_id.to_owned()))?;
    let start = start_record(&row)?;
    let entries = database
        .load_script_calls(run_id)?
        .into_iter()
        .map(|call| (CallId(call.call_id), entry(call)));
    Ok(Journal::restore(start, entries)?)
}

/// The start record `row` holds.
pub fn start_record(row: &ScriptRunRow) -> Result<StartRecord, ScriptJournalError> {
    serde_json::from_str(&row.start).map_err(|source| ScriptJournalError::StartRecord {
        run_id: row.run_id.clone(),
        source,
    })
}

fn stored_surface(surface: Surface) -> ScriptSurface {
    match surface {
        Surface::Code => ScriptSurface::Code,
        Surface::Automation => ScriptSurface::Automation,
    }
}

fn entry(call: ScriptCall) -> Entry {
    Entry {
        name: call.name,
        request: call.request,
        replay_safe: call.replay_safe,
        charged: call.charged,
        state: match (call.settlement, call.handle) {
            (Some(settlement), _) => CallState::Settled(Settlement {
                seq: settlement.seq,
                ok: settlement.ok,
                result: settlement.result,
                at_unix_micros: settlement.at_unix_micros,
            }),
            (None, Some(handle)) => CallState::Started { handle },
            (None, None) => CallState::Issued,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use caudra_storage::StateDir;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use workcell_js_runtime::{
        CallClass, CallPolicy, DurableRun, HostCall, Image, Limits, Refusal, Runtime, State, Stop,
        source_digest,
    };

    use super::*;
    use crate::StoredSession;

    const CWD: &str = "/project";
    const MODEL: &str = "test/model";
    const RUN_ID: &str = "script-run";
    const REFERENCE_RUN_ID: &str = "reference-run";
    const SEED: u64 = 42;
    const START_UNIX_MS: u64 = 1_767_225_600_000;
    const MICROS_PER_MILLI: u64 = 1_000;
    const MICROS_PER_SECOND: u64 = 1_000_000;
    const RESUMED_AT_SECONDS: u64 = 100;
    const NO_SYNC_CALLS: &str = "the test prelude makes no synchronous calls";
    const INTERRUPTED: &str = "interrupted";
    const HANDLE: &str = r#"{"job":1}"#;
    const PRELUDE: &str = r#""use strict";
(() => {
  const call = globalThis.__call;
  Object.defineProperty(globalThis, "host", {
    value: (name, ...args) => call(name, JSON.stringify(args)),
  });
  return (json) => JSON.parse(json);
})()"#;
    const SOURCE: &str = r#"
const a = await host("a", 1, Date.now());
const b = await host("b", a, Date.now());
return { a, b, now: Date.now() };
"#;

    static IMAGE: LazyLock<Image> = LazyLock::new(|| {
        let runtime = smol::block_on(Runtime::shared()).expect("compile the JavaScript guest");
        Image::prepare(&runtime, PRELUDE, Limits::default()).expect("prepare the prelude")
    });

    /// Every call may be made again on a resume.
    struct ReplayAll;

    impl CallPolicy for ReplayAll {
        fn classify(&self, _call: &HostCall) -> CallClass {
            CallClass {
                replay_safe: true,
                ..CallClass::default()
            }
        }

        fn refusal(&self, refusal: Refusal) -> String {
            match refusal {
                Refusal::Interrupted | Refusal::OverBudget { .. } => INTERRUPTED.to_owned(),
            }
        }
    }

    fn at(seconds: u64) -> u64 {
        START_UNIX_MS * MICROS_PER_MILLI + seconds * MICROS_PER_SECOND
    }

    fn answer(call: &HostCall) -> String {
        let args: Value = serde_json::from_str(&call.args).expect("args JSON");
        json!({ "name": call.name, "args": args }).to_string()
    }

    fn refuse_sync(_: &str, _: &str) -> Result<String, Stop> {
        Err(Stop {
            reason: NO_SYNC_CALLS.to_owned(),
        })
    }

    fn start_record() -> StartRecord {
        StartRecord {
            surface: Surface::Code,
            seed: SEED,
            start_unix_ms: START_UNIX_MS,
            deadline_unix_ms: None,
            fingerprint: IMAGE.fingerprint().digest(),
            source: source_digest(SOURCE),
            inputs: None,
            call_budget: None,
        }
    }

    fn open(
        sink: StoredJournal,
        journal: Journal,
    ) -> (DurableRun<StoredJournal>, Vec<HostCall>, State) {
        let (durable, step) = DurableRun::open(
            &IMAGE,
            SOURCE,
            journal,
            refuse_sync,
            sink,
            ReplayAll,
            at(RESUMED_AT_SECONDS),
        )
        .expect("open");
        (durable, step.dispatch, step.state)
    }

    fn begin(
        state_dir: &StateDir,
        run_id: &str,
        session_id: SessionId,
    ) -> (DurableRun<StoredJournal>, Vec<HostCall>) {
        let database = SessionDatabase::open(state_dir).expect("open database");
        let (sink, journal) = StoredJournal::begin(
            database,
            run_id.to_owned(),
            session_id,
            None,
            None,
            start_record(),
        )
        .expect("begin");
        let (durable, dispatch, _) = open(sink, journal);
        (durable, dispatch)
    }

    /// Settles the one call `dispatch` holds at `seconds`, returning what the run asks next.
    fn settle_next(
        durable: &mut DurableRun<StoredJournal>,
        dispatch: &[HostCall],
        seconds: u64,
    ) -> (Vec<HostCall>, State) {
        let [call] = dispatch else {
            panic!("expected one call to dispatch, got {dispatch:?}");
        };
        let step = durable
            .settle(call.id, Ok(&answer(call)), at(seconds))
            .expect("settle");
        (step.dispatch, step.state)
    }

    #[test]
    fn a_started_call_is_reattached_from_the_database_with_its_handle() {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(MODEL, CWD);
        session.save(&state_dir).unwrap();

        let (mut crashed, dispatch) = begin(&state_dir, RUN_ID, session.id);
        let [first] = &dispatch[..] else {
            panic!("expected one call to dispatch, got {dispatch:?}");
        };
        crashed
            .started(first.id, HANDLE.to_owned())
            .expect("started");
        drop(crashed);

        let database = SessionDatabase::open(&state_dir).unwrap();
        let (sink, journal) = StoredJournal::resume(database, RUN_ID.to_owned()).unwrap();
        let (_resumed, step) = DurableRun::open(
            &IMAGE,
            SOURCE,
            journal,
            refuse_sync,
            sink,
            ReplayAll,
            at(RESUMED_AT_SECONDS),
        )
        .expect("open");
        assert!(step.dispatch.is_empty());
        assert_eq!(step.reattach, [(first.clone(), HANDLE.to_owned())]);
    }

    #[test]
    fn a_run_resumed_from_the_database_returns_what_an_uninterrupted_run_does() {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(MODEL, CWD);
        session.save(&state_dir).unwrap();

        let (mut reference, dispatch) = begin(&state_dir, REFERENCE_RUN_ID, session.id);
        let (dispatch, _) = settle_next(&mut reference, &dispatch, 1);
        let (_, expected) = settle_next(&mut reference, &dispatch, 2);
        assert!(matches!(expected, State::Fulfilled(Some(_))));

        let (mut crashed, dispatch) = begin(&state_dir, RUN_ID, session.id);
        settle_next(&mut crashed, &dispatch, 1);
        drop(crashed);

        let database = SessionDatabase::open(&state_dir).unwrap();
        let (sink, journal) = StoredJournal::resume(database, RUN_ID.to_owned()).unwrap();
        let (mut resumed, dispatch, _) = open(sink, journal);
        let names: Vec<&str> = dispatch.iter().map(|call| call.name.as_str()).collect();
        assert_eq!(names, ["b"]);
        let (_, state) = settle_next(&mut resumed, &dispatch, 2);

        assert_eq!(state, expected);
        let database = SessionDatabase::open(&state_dir).unwrap();
        let row = database.load_script_run(RUN_ID).unwrap().unwrap();
        let State::Fulfilled(result) = &state else {
            unreachable!("asserted fulfilled above");
        };
        assert_eq!(
            (row.status, row.detail.as_ref()),
            (ScriptRunStatus::Fulfilled, result.as_ref())
        );
        let (_, stored) = StoredJournal::resume(database, RUN_ID.to_owned()).unwrap();
        assert_eq!(&stored, resumed.journal());
        let (_, reference_stored) = StoredJournal::resume(
            SessionDatabase::open(&state_dir).unwrap(),
            REFERENCE_RUN_ID.to_owned(),
        )
        .unwrap();
        assert_eq!(
            stored.entries().collect::<Vec<_>>(),
            reference_stored.entries().collect::<Vec<_>>()
        );
    }
}
