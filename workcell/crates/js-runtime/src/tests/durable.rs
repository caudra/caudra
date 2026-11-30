use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use test_case::test_case;

use super::{Recorder, SEED, START_UNIX_MS, fulfilled, image};
use crate::{
    CallClass, CallId, CallPolicy, CallState, DurableError, DurableRun, Ending, Entry, HostCall,
    Image, Journal, JournalDivergence, JournalError, JournalSink, Limits, MAX_JOURNAL_BYTES,
    Refusal, Settlement, StartRecord, State, Step, Stop, Surface, SyncHost, Termination,
    source_digest,
};

const MICROS_PER_MILLI: u64 = 1_000;
const MILLIS_PER_SECOND: u64 = 1_000;
const MICROS_PER_SECOND: u64 = 1_000_000;
const START_MICROS: u64 = START_UNIX_MS * MICROS_PER_MILLI;
const RESUMED_AT_SECONDS: u64 = 100;
const SEQUENTIAL: &str = r#"
const a = await host("a", 1);
const b = await host("b", a);
const c = await host("c", b);
return { a, b, c };
"#;
const ALL: &str = r#"
const order = [];
const calls = ["a", "b", "c"].map((name, i) => host(name, i).then((value) => { order.push(name); return value; }));
const values = await Promise.all(calls);
const after = await host("after", order);
return { values, order, after };
"#;
const UNAWAITED: &str = r#"host("unawaited", 1); return await host("awaited", 2);"#;
const DATES: &str = r#"
const t0 = Date.now();
const a = await host("a", t0);
const t1 = Date.now();
const b = await host("b", t1, new Date().toISOString());
return { t0, t1, t2: Date.now() };
"#;
const GUARDED: &str =
    r#"try { return await host("charge", 1); } catch (e) { return "caught: " + e.message; }"#;
const ARGUMENT_FROM_HOST: &str = r#"return await host("a", sink("x"));"#;
const NAME_FROM_HOST: &str = r#"return await host(sink("x"));"#;
const FIRST_REPLY: &str = "one";
const SECOND_REPLY: &str = "two";
const OTHER_SOURCE: &str = "return 2;";
const DEADLINE_SECONDS: u64 = 1;
const LATE_SECONDS: u64 = 2;
const INTERRUPTED: &str = "interrupted";

/// Declares every call replay-safe or none, and rejects an interrupted one with [`INTERRUPTED`].
struct Policy {
    replay_safe: bool,
}

impl CallPolicy for Policy {
    fn classify(&self, _call: &HostCall) -> CallClass {
        CallClass {
            replay_safe: self.replay_safe,
        }
    }

    fn refusal(&self, refusal: Refusal) -> String {
        match refusal {
            Refusal::Interrupted => INTERRUPTED.to_owned(),
        }
    }
}

#[derive(Default)]
struct Recorded {
    journal: Option<Journal>,
    ending: Option<Ending>,
    refuse_issued: bool,
    replayed: Vec<(usize, usize)>,
}

/// A sink that mirrors the journal in memory, as storage would persist it.
#[derive(Clone, Default)]
struct Memory(Arc<Mutex<Recorded>>);

impl Memory {
    fn new(journal: &Journal) -> Self {
        let memory = Self::default();
        memory.recorded().journal = Some(journal.clone());
        memory
    }

    fn refusing(journal: &Journal) -> Self {
        let memory = Self::new(journal);
        memory.recorded().refuse_issued = true;
        memory
    }

    fn recorded(&self) -> MutexGuard<'_, Recorded> {
        self.0.lock().expect("recorded lock")
    }

    fn journal(&self) -> Journal {
        self.recorded().journal.clone().expect("journal")
    }

    fn ending(&self) -> Option<Ending> {
        self.recorded().ending.clone()
    }
}

impl JournalSink for Memory {
    type Error = JournalError;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), JournalError> {
        let mut recorded = self.recorded();
        if recorded.refuse_issued {
            return Err(JournalError::Full);
        }
        let journal = recorded.journal.as_mut().expect("journal");
        calls
            .iter()
            .try_for_each(|(call, entry)| journal.issue(*call, entry.clone()))
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), JournalError> {
        let mut recorded = self.recorded();
        let journal = recorded.journal.as_mut().expect("journal");
        journal.settle(call, settlement.clone())
    }

    fn finish(&mut self, ending: &Ending) -> Result<(), JournalError> {
        self.recorded().ending = Some(ending.clone());
        Ok(())
    }

    fn replaying(&mut self, delivered: usize, total: usize) {
        self.recorded().replayed.push((delivered, total));
    }
}

fn start_record(image: &Image, source: &str) -> StartRecord {
    StartRecord {
        surface: Surface::Code,
        seed: SEED,
        start_unix_ms: START_UNIX_MS,
        deadline_unix_ms: None,
        fingerprint: image.fingerprint().digest(),
        source: source_digest(source),
        store: None,
    }
}

fn at(seconds: u64) -> u64 {
    START_MICROS + seconds * MICROS_PER_SECOND
}

fn answer(call: &HostCall) -> String {
    let args: Value = serde_json::from_str(&call.args).expect("args JSON");
    json!({ "name": call.name, "args": args }).to_string()
}

fn replying(reply: &'static str) -> impl SyncHost + 'static {
    move |_: &str, _: &str| -> Result<String, Stop> { Ok(json!({ "ok": reply }).to_string()) }
}

fn open(
    image: &Image,
    source: &str,
    journal: Journal,
    replay_safe: bool,
    sync: impl SyncHost + 'static,
) -> Result<(DurableRun<Memory>, Step, Memory), DurableError> {
    let sink = Memory::new(&journal);
    let (durable, step) = DurableRun::open(
        image,
        source,
        journal,
        sync,
        sink.clone(),
        Policy { replay_safe },
        at(RESUMED_AT_SECONDS),
    )?;
    Ok((durable, step, sink))
}

/// One attempt at a run: the calls it handed out and where the script stands.
struct Attempt {
    durable: DurableRun<Memory>,
    sink: Memory,
    dispatched: Vec<HostCall>,
    state: State,
}

impl Attempt {
    fn open(image: &Image, source: &str, journal: Journal, replay_safe: bool) -> Self {
        let (durable, step, sink) = open(
            image,
            source,
            journal,
            replay_safe,
            Recorder::default().host(),
        )
        .expect("open");
        Self {
            durable,
            sink,
            dispatched: step.dispatch,
            state: step.state,
        }
    }

    fn fresh(image: &Image, source: &str) -> Self {
        Self::open(
            image,
            source,
            Journal::new(start_record(image, source)),
            true,
        )
    }

    /// Settles `order[index]` at second `index + 1`, answering from the calls this attempt
    /// dispatched.
    fn settle(&mut self, order: &[u32], from: usize) {
        for (index, call) in order.iter().enumerate().skip(from) {
            let host_call = self
                .dispatched
                .iter()
                .find(|dispatched| dispatched.id.0 == *call)
                .expect("settled calls were dispatched by this attempt")
                .clone();
            let step = self
                .durable
                .settle(host_call.id, Ok(&answer(&host_call)), at(index as u64 + 1))
                .expect("settle");
            self.dispatched.extend(step.dispatch);
            self.state = step.state;
        }
    }
}

fn names(calls: &[HostCall]) -> Vec<&str> {
    calls.iter().map(|call| call.name.as_str()).collect()
}

#[test_case(SEQUENTIAL, &[0, 1, 2], 0; "sequential_before_any_settlement")]
#[test_case(SEQUENTIAL, &[0, 1, 2], 1; "sequential_after_one")]
#[test_case(SEQUENTIAL, &[0, 1, 2], 2; "sequential_after_two")]
#[test_case(ALL, &[2, 1, 0, 3], 1; "promise_all_reverse_after_one")]
#[test_case(ALL, &[2, 1, 0, 3], 2; "promise_all_reverse_after_two")]
#[test_case(ALL, &[2, 1, 0, 3], 3; "promise_all_reverse_after_three")]
#[test_case(UNAWAITED, &[0, 1], 1; "unawaited_settled_first")]
#[test_case(UNAWAITED, &[1, 0], 1; "unawaited_settled_after_the_result")]
#[test_case(DATES, &[0, 1], 1; "dates")]
fn a_resumed_run_makes_the_same_calls_and_returns_the_same_result(
    source: &str,
    order: &[u32],
    crash_after: usize,
) {
    let image = image(Limits::default());
    let mut reference = Attempt::fresh(&image, source);
    reference.settle(order, 0);

    let mut crashed = Attempt::fresh(&image, source);
    crashed.settle(&order[..crash_after], 0);
    let journal = crashed.sink.journal();
    drop(crashed);
    let mut resumed = Attempt::open(&image, source, journal, true);
    resumed.settle(order, crash_after);

    assert_eq!(resumed.state, reference.state);
    assert!(matches!(resumed.state, State::Fulfilled(Some(_))));
    assert_eq!(resumed.sink.journal(), reference.sink.journal());
    assert_eq!(resumed.durable.journal(), reference.durable.journal());
    let settled_before = &order[..crash_after];
    let unsettled: Vec<&HostCall> = reference
        .dispatched
        .iter()
        .filter(|call| !settled_before.contains(&call.id.0))
        .collect();
    assert_eq!(resumed.dispatched.iter().collect::<Vec<_>>(), unsettled);
}

#[test]
fn dates_read_the_recorded_delivery_times_after_a_resume() {
    let image = image(Limits::default());
    let mut crashed = Attempt::fresh(&image, DATES);
    crashed.settle(&[0], 0);
    let journal = crashed.sink.journal();
    drop(crashed);
    let mut resumed = Attempt::open(&image, DATES, journal, true);
    resumed.settle(&[0, 1], 1);
    let millis = |seconds: u64| at(seconds) / MICROS_PER_MILLI;
    assert_eq!(
        fulfilled(&resumed.state),
        json!({ "t0": millis(0), "t1": millis(1), "t2": millis(2) })
    );
}

#[test]
fn an_interrupted_call_that_is_not_replay_safe_rejects_and_is_never_dispatched_again() {
    let image = image(Limits::default());
    let crashed = Attempt::open(
        &image,
        GUARDED,
        Journal::new(start_record(&image, GUARDED)),
        false,
    );
    assert_eq!(names(&crashed.dispatched), ["charge"]);
    let journal = crashed.sink.journal();
    drop(crashed);

    let resumed = Attempt::open(&image, GUARDED, journal, false);
    let expected = State::Fulfilled(Some(json!(format!("caught: {INTERRUPTED}")).to_string()));
    assert!(resumed.dispatched.is_empty());
    assert_eq!(resumed.state, expected);
    assert!(matches!(
        &resumed.sink.journal().get(CallId(0)).expect("charge").state,
        CallState::Settled(Settlement { ok: false, result, .. }) if result == INTERRUPTED
    ));

    let again = Attempt::open(&image, GUARDED, resumed.sink.journal(), false);
    assert!(again.dispatched.is_empty());
    assert_eq!(again.state, expected);
    assert_eq!(again.sink.journal(), resumed.sink.journal());
}

#[test]
fn an_interrupted_replay_safe_call_is_dispatched_again_exactly_once() {
    let image = image(Limits::default());
    let crashed = Attempt::fresh(&image, GUARDED);
    let journal = crashed.sink.journal();
    drop(crashed);

    let declared_unsafe_now = false;
    let mut resumed = Attempt::open(&image, GUARDED, journal, declared_unsafe_now);
    assert_eq!(names(&resumed.dispatched), ["charge"]);
    resumed.settle(&[0], 0);
    assert_eq!(names(&resumed.dispatched), ["charge"]);
    assert_eq!(resumed.sink.journal().len(), 1);
    assert!(matches!(resumed.state, State::Fulfilled(Some(_))));
}

#[test_case(ARGUMENT_FROM_HOST, "a", "a"; "changed_argument")]
#[test_case(NAME_FROM_HOST, FIRST_REPLY, SECOND_REPLY; "changed_name")]
fn a_resume_that_makes_a_different_call_diverges(source: &str, recorded: &str, made: &str) {
    let image = image(Limits::default());
    let journal = Journal::new(start_record(&image, source));
    let (crashed, _, sink) =
        open(&image, source, journal, true, replying(FIRST_REPLY)).expect("first attempt");
    drop(crashed);

    let error = open(&image, source, sink.journal(), true, replying(SECOND_REPLY))
        .err()
        .expect("divergence");
    match &error {
        DurableError::Divergence(JournalDivergence::Request {
            call,
            expected,
            actual,
        }) => {
            assert_eq!(*call, CallId(0));
            assert_eq!(
                (expected.name.as_str(), actual.name.as_str()),
                (recorded, made)
            );
            assert_ne!(expected, actual);
        }
        other => panic!("expected a request divergence, got {other:?}"),
    }
}

#[test]
fn a_divergence_is_recorded_as_the_run_ending() {
    let image = image(Limits::default());
    let journal = Journal::new(start_record(&image, NAME_FROM_HOST));
    let (crashed, _, sink) =
        open(&image, NAME_FROM_HOST, journal, true, replying(FIRST_REPLY)).expect("first attempt");
    drop(crashed);
    let resumed_sink = Memory::new(&sink.journal());
    let error = DurableRun::open(
        &image,
        NAME_FROM_HOST,
        sink.journal(),
        replying(SECOND_REPLY),
        resumed_sink.clone(),
        Policy { replay_safe: true },
        at(RESUMED_AT_SECONDS),
    )
    .err()
    .expect("divergence");
    assert_eq!(
        resumed_sink.ending(),
        Some(Ending::Failed(error.to_string()))
    );
}

#[test]
fn a_changed_runtime_refuses_to_resume() {
    let recorded_image = image(Limits::default());
    let crashed = Attempt::fresh(&recorded_image, SEQUENTIAL);
    let journal = crashed.sink.journal();
    drop(crashed);
    let changed_image = image(Limits {
        polls: Limits::default().polls + 1,
        ..Limits::default()
    });
    let error = open(
        &changed_image,
        SEQUENTIAL,
        journal,
        true,
        Recorder::default().host(),
    )
    .err()
    .expect("refusal");
    assert!(matches!(
        error,
        DurableError::FingerprintChanged { ref recorded, ref current }
            if *recorded == recorded_image.fingerprint().digest()
                && *current == changed_image.fingerprint().digest()
    ));
}

#[test]
fn a_changed_script_refuses_to_resume() {
    let image = image(Limits::default());
    let journal = Journal::new(start_record(&image, SEQUENTIAL));
    let error = open(
        &image,
        OTHER_SOURCE,
        journal,
        true,
        Recorder::default().host(),
    )
    .err()
    .expect("refusal");
    assert!(matches!(error, DurableError::SourceChanged { .. }));
}

#[test]
fn a_settlement_past_the_deadline_ends_the_run() {
    let image = image(Limits::default());
    let mut start = start_record(&image, SEQUENTIAL);
    start.deadline_unix_ms = Some(START_UNIX_MS + DEADLINE_SECONDS * MILLIS_PER_SECOND);
    let sink = Memory::new(&Journal::new(start.clone()));
    let (mut durable, step) = DurableRun::open(
        &image,
        SEQUENTIAL,
        Journal::new(start.clone()),
        Recorder::default().host(),
        sink.clone(),
        Policy { replay_safe: true },
        at(0),
    )
    .expect("open");
    let call = &step.dispatch[0];
    let error = durable
        .settle(call.id, Ok(&answer(call)), at(LATE_SECONDS))
        .expect_err("deadline");
    assert!(matches!(error, DurableError::DeadlineExpired { .. }));
    assert_eq!(sink.ending(), Some(Ending::Failed(error.to_string())));
    assert!(matches!(
        durable.settle(call.id, Ok(&answer(call)), at(0)),
        Err(DurableError::Ended)
    ));
    let resumed = DurableRun::open(
        &image,
        SEQUENTIAL,
        sink.journal(),
        Recorder::default().host(),
        Memory::new(&sink.journal()),
        Policy { replay_safe: true },
        at(LATE_SECONDS),
    );
    assert!(matches!(resumed, Err(DurableError::DeadlineExpired { .. })));
}

#[test]
fn a_call_whose_issue_record_fails_is_never_dispatched() {
    let image = image(Limits::default());
    let journal = Journal::new(start_record(&image, SEQUENTIAL));
    let sink = Memory::refusing(&journal);
    let opened = DurableRun::open(
        &image,
        SEQUENTIAL,
        journal,
        Recorder::default().host(),
        sink.clone(),
        Policy { replay_safe: true },
        at(0),
    );
    assert!(matches!(opened, Err(DurableError::Sink(_))));
    assert!(sink.journal().is_empty());
}

#[test]
fn a_result_past_the_byte_bound_ends_the_run_before_it_is_applied() {
    let image = image(Limits::default());
    let mut attempt = Attempt::fresh(&image, SEQUENTIAL);
    let call = attempt.dispatched[0].id;
    let oversized = json!("x".repeat(MAX_JOURNAL_BYTES)).to_string();
    let error = attempt
        .durable
        .settle(call, Ok(&oversized), at(1))
        .expect_err("too large");
    assert!(matches!(
        error,
        DurableError::Journal(JournalError::TooLarge)
    ));
    assert!(matches!(
        attempt.sink.journal().get(call).expect("issued").state,
        CallState::Issued
    ));
}

#[test]
fn settling_a_call_that_is_not_waiting_is_refused_without_ending_the_run() {
    let image = image(Limits::default());
    let mut attempt = Attempt::fresh(&image, SEQUENTIAL);
    assert!(matches!(
        attempt.durable.settle(CallId(7), Ok("null"), at(1)),
        Err(DurableError::UnknownCall(CallId(7)))
    ));
    attempt.settle(&[0, 1, 2], 0);
    assert!(matches!(attempt.state, State::Fulfilled(Some(_))));
    assert!(matches!(
        attempt.sink.ending(),
        Some(Ending::Fulfilled(Some(_)))
    ));
}

#[test]
fn a_resume_reports_each_journaled_delivery_it_feeds_back() {
    let image = image(Limits::default());
    let mut crashed = Attempt::fresh(&image, SEQUENTIAL);
    crashed.settle(&[0, 1], 0);
    let journal = crashed.sink.journal();
    drop(crashed);
    let resumed = Attempt::open(&image, SEQUENTIAL, journal, true);
    assert_eq!(resumed.sink.recorded().replayed, [(0, 2), (1, 2)]);
    assert_eq!(names(&resumed.dispatched), ["c"]);
}

/// `UNAWAITED` returns once `awaited` settles, while its other call is still running.
#[test_case(true; "once_the_unawaited_call_settles")]
#[test_case(false; "when_cancelled_first")]
fn a_draining_run_records_the_scripts_ending_after_its_calls(settle_unawaited: bool) {
    let image = image(Limits::default());
    let journal = Journal::new(start_record(&image, UNAWAITED));
    let sink = Memory::new(&journal);
    let mut durable = DurableRun::new(
        &image,
        journal,
        Recorder::default().host(),
        sink.clone(),
        Policy { replay_safe: true },
    )
    .expect("new")
    .draining();
    let step = durable.start(UNAWAITED, at(0)).expect("start");
    let [unawaited, awaited] = &step.dispatch[..] else {
        panic!("expected two calls, got {:?}", step.dispatch);
    };
    let returned = durable
        .settle(awaited.id, Ok(&answer(awaited)), at(1))
        .expect("settle");
    let State::Fulfilled(result) = returned.state else {
        panic!("expected a result, got {:?}", returned.state);
    };
    assert_eq!(sink.ending(), None);
    match settle_unawaited {
        true => {
            durable
                .settle(unawaited.id, Ok(&answer(unawaited)), at(2))
                .expect("settle");
        }
        false => durable.cancel().expect("cancel"),
    }
    assert_eq!(sink.ending(), Some(Ending::Fulfilled(result)));
}

#[test_case(&[], Some(Ending::Terminated(Termination::Cancelled)); "a_waiting_run_is_recorded_as_cancelled")]
#[test_case(&[0, 1, 2], None; "a_finished_run_keeps_its_ending")]
fn cancelling_a_run_records_its_end_once(order: &[u32], expected: Option<Ending>) {
    let image = image(Limits::default());
    let mut attempt = Attempt::fresh(&image, SEQUENTIAL);
    attempt.settle(order, 0);
    let before = attempt.sink.ending();
    let sink = attempt.sink.clone();
    attempt.durable.cancel().expect("cancel");
    assert_eq!(sink.ending(), expected.or(before));
}
