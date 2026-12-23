//! Every corpus snippet, resumed from each point its journal was written at, as a crash right
//! after that write would leave it. No call unsafe to repeat is made twice. A resume with no such
//! call in flight ends as the uninterrupted run did, one with such a call in flight rejects it as
//! interrupted, and a durable call whose start returned is waited on again, never started again.

use std::collections::HashMap;
use std::iter;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use caudra_storage::sessions::SessionError;
use serde_json::Value;
use test_case::test_case;
use workcell_js_runtime::{
    CallId, CallState, Ending, Entry, Journal, JournalSink, Settlement, StartRecord, Surface,
    source_digest,
};

use crate::cancel::CancelToken;
use crate::code::js::store::{Inputs, RunJournal, Shared, Store};
use crate::code::js::{JsRunner, MAX_HOST_CALLS, Prepared, StartedWith, Status, image};
use crate::code::runner::{
    ErrorCode, ScriptCall, ScriptError, ScriptErrorKind, ScriptHost, ScriptInvocation,
    ScriptOutput, ScriptReply, ScriptStatus,
};

#[path = "../corpus/host.rs"]
mod host;

use self::host::{CORPUS, CorpusHost, Dispatch, Dispatches};

const RUN_ID: &str = "corpus";
const SEED: u64 = 7;
const START_UNIX_MS: u64 = 1_767_225_600_000;
const CODE_FIELD: &str = "code";

/// The journal as one write left it, and how many calls had been dispatched by then.
struct Point {
    journal: Journal,
    dispatched: usize,
}

struct Recorded {
    journal: Journal,
    points: Vec<Point>,
}

/// Keeps the journal in memory as storage would, and the journal after every write.
#[derive(Clone)]
struct Memory {
    recorded: Arc<Mutex<Recorded>>,
    dispatches: Dispatches,
}

impl Memory {
    fn new(journal: Journal, dispatches: Dispatches) -> Self {
        Self {
            recorded: Arc::new(Mutex::new(Recorded {
                journal,
                points: Vec::new(),
            })),
            dispatches,
        }
    }

    fn recorded(&self) -> MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn written(&self, write: impl FnOnce(&mut Journal)) -> Result<(), SessionError> {
        let dispatched = self
            .dispatches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let mut recorded = self.recorded();
        write(&mut recorded.journal);
        let journal = recorded.journal.clone();
        recorded.points.push(Point {
            journal,
            dispatched,
        });
        Ok(())
    }
}

impl JournalSink for Memory {
    type Error = SessionError;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), SessionError> {
        self.written(|journal| {
            for (call, entry) in calls {
                journal.issue(*call, entry.clone()).expect("a new call");
            }
        })
    }

    fn started(&mut self, call: CallId, handle: &str) -> Result<(), SessionError> {
        self.written(|journal| {
            journal
                .start_call(call, handle.to_owned())
                .expect("an issued call");
        })
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), SessionError> {
        self.written(|journal| {
            journal
                .settle(call, settlement.clone())
                .expect("an unsettled call");
        })
    }

    fn finish(&mut self, _ending: &Ending) -> Result<(), SessionError> {
        Ok(())
    }
}

impl RunJournal for Memory {
    fn end(&mut self, _ending: &Ending, _store: &str) -> Result<(), SessionError> {
        Ok(())
    }

    fn settled_reading(
        &mut self,
        call: CallId,
        settlement: &Settlement,
        _read: Vec<String>,
    ) -> Result<(), SessionError> {
        self.settled(call, settlement)
    }
}

/// One attempt at a run: what it output, the journal it ended with and after each write, and the
/// calls it dispatched.
struct Attempt {
    output: ScriptOutput,
    journal: Journal,
    points: Vec<Point>,
    dispatches: Vec<Dispatch>,
}

fn source(name: &str) -> &'static str {
    CORPUS
        .iter()
        .find_map(|(snippet, source)| (*snippet == name).then_some(*source))
        .expect("a corpus snippet")
}

/// The snippet as JavaScript, and the record a run of it starts from.
fn prepare(code: &str) -> (String, StartRecord) {
    let host: Arc<dyn ScriptHost> = CorpusHost::new(Dispatches::default(), None);
    let status = Status::new(host.clone());
    let javascript = smol::block_on(JsRunner::default().check(code.to_owned(), &status))
        .unwrap_or_else(|output| panic!("{output:?}"));
    let image = smol::block_on(image(&*status)).expect("the runtime loads");
    let inputs = Inputs {
        store: Store::default(),
        namespaces: host.namespaces(),
        bindings: host.bindings(),
        read: host.read(),
    };
    let start = StartRecord {
        surface: Surface::Code,
        seed: SEED,
        start_unix_ms: START_UNIX_MS,
        deadline_unix_ms: None,
        fingerprint: image.fingerprint().digest(),
        source: source_digest(&javascript),
        inputs: Some(inputs.to_json()),
        call_budget: Some(MAX_HOST_CALLS),
    };
    (javascript, start)
}

/// Runs `javascript` from `journal`: from its start when it holds no call, else as a resume.
fn attempt(javascript: &str, journal: Journal) -> Attempt {
    let dispatches = Dispatches::default();
    let host: Arc<dyn ScriptHost> = CorpusHost::new(dispatches.clone(), None);
    let memory = Memory::new(journal.clone(), dispatches.clone());
    let Inputs {
        store,
        namespaces,
        bindings,
        ..
    } = Inputs::parse(journal.start().inputs.as_deref().expect("inputs")).expect("inputs");
    let status = Status::new(host.clone());
    let image = smol::block_on(image(&*status)).expect("the runtime loads");
    let prepared = Prepared {
        image,
        javascript: javascript.to_owned(),
        run_id: RUN_ID.to_owned(),
        journal,
        journal_sink: Some(Box::new(memory.clone())),
        shared: Shared::new(store, false),
        started_with: StartedWith {
            namespaces,
            bindings,
            gone: Vec::new(),
        },
        read: Vec::new(),
        host,
        status,
        cancel: CancelToken::none(),
        started: Instant::now(),
    };
    let output = smol::block_on(prepared.drive()).expect("the run was not cancelled");
    let Recorded { journal, points } = Arc::into_inner(memory.recorded)
        .expect("the run let go of its journal")
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    let dispatches = dispatches
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    Attempt {
        output: ScriptOutput {
            duration_ms: 0,
            ..output
        },
        journal,
        points,
        dispatches,
    }
}

fn key(call: CallId) -> String {
    format!("{RUN_ID}:{}", call.0)
}

/// Whether `call` settled in `journal` as refused for having been in flight at a crash.
fn interrupted(journal: &Journal, call: CallId) -> bool {
    let Some(CallState::Settled(settlement)) = journal.get(call).map(|entry| &entry.state) else {
        return false;
    };
    let rejection: Value = serde_json::from_str(&settlement.result).unwrap_or_default();
    !settlement.ok && rejection[CODE_FIELD] == ErrorCode::Interrupted.as_str()
}

#[test_case("one_call")]
#[test_case("fan_out")]
#[test_case("all_settled")]
#[test_case("read_transform_write")]
#[test_case("poll_until")]
#[test_case("catch_by_code")]
#[test_case("with_timeout")]
#[test_case("unawaited_failure")]
#[test_case("near_budget")]
#[test_case("commission_wait")]
#[test_case("large_print")]
#[test_case("structured_result")]
fn every_crash_point_resumes_without_repeating_an_unsafe_call(name: &str) {
    let (javascript, start) = prepare(source(name));
    let baseline = attempt(&javascript, Journal::new(start.clone()));
    assert_eq!(
        baseline.output.status,
        ScriptStatus::Completed,
        "{name}: {:?}",
        baseline.output
    );
    let before_any_write = Point {
        journal: Journal::new(start),
        dispatched: 0,
    };
    let points: Vec<&Point> = iter::once(&before_any_write)
        .chain(&baseline.points)
        .collect();
    for (index, point) in points.iter().enumerate() {
        let made_before_crash = points
            .get(index + 1)
            .map_or(baseline.dispatches.len(), |next| next.dispatched);
        let resumed = attempt(&javascript, point.journal.clone());
        let at = format!("{name} resumed after write {index}");

        let mut unsafe_made: HashMap<&str, usize> = HashMap::new();
        for dispatch in baseline.dispatches[..made_before_crash]
            .iter()
            .chain(&resumed.dispatches)
            .filter(|dispatch| !dispatch.replay_safe && !dispatch.reattached)
        {
            *unsafe_made.entry(&dispatch.key).or_default() += 1;
        }
        assert!(
            unsafe_made.values().all(|&made| made == 1),
            "{at}: {unsafe_made:?}"
        );

        let in_flight: Vec<CallId> = point
            .journal
            .entries()
            .filter(|(_, entry)| entry.state == CallState::Issued && !entry.replay_safe)
            .map(|(call, _)| call)
            .collect();
        for &call in &in_flight {
            assert!(
                interrupted(&resumed.journal, call),
                "{at}: call {} {:?}",
                call.0,
                resumed.journal.get(call)
            );
        }

        for (call, _) in point
            .journal
            .entries()
            .filter(|(_, entry)| matches!(entry.state, CallState::Started { .. }))
        {
            let attempts: Vec<bool> = resumed
                .dispatches
                .iter()
                .filter(|dispatch| dispatch.key == key(call))
                .map(|dispatch| dispatch.reattached)
                .collect();
            assert_eq!(attempts, [true], "{at}: call {}", call.0);
        }

        if in_flight.is_empty() {
            assert_eq!(resumed.output, baseline.output, "{at}");
            assert_eq!(resumed.journal.len(), baseline.journal.len(), "{at}");
        }
    }
}
