use super::{PROMISES, PROMISES_RESULT, Recorder, SEED, fulfilled, image, options};
use crate::{CallId, Delivery, Divergence, Error, HostCall, Image, Limits, Progress, Run, State};

const FAST: &str = r#""fast-result""#;
const SLOW: &str = r#"{"n":1}"#;
const BOOM: &str = "boom";
const NULL: &str = "null";
/// PROMISES settled as fast, slow, bad, then the unawaited call.
const LIVE: [(u32, Result<&str, &str>); 4] =
    [(1, Ok(FAST)), (0, Ok(SLOW)), (3, Err(BOOM)), (2, Ok(NULL))];
/// The same settlements arriving in another order; each arrives only once its call has started.
const SHUFFLED: [(u32, Result<&str, &str>); 4] =
    [(2, Ok(NULL)), (0, Ok(SLOW)), (1, Ok(FAST)), (3, Err(BOOM))];
const ALL: &str = r#"
const order = [];
const calls = ["a", "b", "c"].map((name) => host(name).then((value) => { order.push(name); return value; }));
const values = await Promise.all(calls);
return { values, order };
"#;
const ALL_REVERSE: [(u32, Result<&str, &str>); 3] =
    [(2, Ok(r#""C""#)), (1, Ok(r#""B""#)), (0, Ok(r#""A""#))];
const ALL_FORWARD: [(u32, Result<&str, &str>); 3] =
    [(0, Ok(r#""A""#)), (1, Ok(r#""B""#)), (2, Ok(r#""C""#))];
const SEQUENTIAL: &str = r#"const a = await host("a"); const b = await host("b"); return [a, b];"#;
const SINGLE: &str = r#"return [await host("a")];"#;
const NEVER_STARTED: u32 = 5;

#[derive(Debug, PartialEq)]
struct Outcome {
    calls: Vec<HostCall>,
    state: State,
    deliveries: Vec<Delivery>,
}

fn delivery(seq: u32, call: u32, ok: bool) -> Delivery {
    Delivery {
        seq,
        call: CallId(call),
        ok,
    }
}

fn settle_all(
    mut run: Run,
    progress: Progress,
    settlements: &[(u32, Result<&str, &str>)],
) -> Outcome {
    let mut calls = progress.calls;
    let mut state = progress.state;
    for (call, outcome) in settlements {
        let progress = run.settle(CallId(*call), *outcome).expect("settle");
        calls.extend(progress.calls);
        state = progress.state;
    }
    Outcome {
        calls,
        state,
        deliveries: run.deliveries().to_vec(),
    }
}

fn live(image: &Image, source: &str, settlements: &[(u32, Result<&str, &str>)]) -> Outcome {
    let mut run = image
        .instantiate(options(SEED), Recorder::default().host())
        .expect("instantiate");
    let progress = run.start(source).expect("start");
    settle_all(run, progress, settlements)
}

fn replay(image: &Image, source: &str, recorded: Vec<Delivery>) -> (Run, Progress) {
    let mut run = image
        .replay(options(SEED), Recorder::default().host(), recorded)
        .expect("replay");
    let progress = run.start(source).expect("start");
    (run, progress)
}

#[test]
fn live_settlements_are_logged_in_delivery_order() {
    let outcome = live(&image(Limits::default()), PROMISES, &LIVE);
    assert_eq!(
        outcome.deliveries,
        [
            delivery(0, 1, true),
            delivery(1, 0, true),
            delivery(2, 3, false),
            delivery(3, 2, true),
        ]
    );
    assert_eq!(
        outcome.state,
        State::Fulfilled(Some(PROMISES_RESULT.to_owned()))
    );
}

#[test]
fn replay_applies_the_recorded_order_whatever_the_arrival_order() {
    let image = image(Limits::default());
    let recorded = live(&image, PROMISES, &LIVE);
    let (run, progress) = replay(&image, PROMISES, recorded.deliveries.clone());
    assert_eq!(settle_all(run, progress, &SHUFFLED), recorded);
}

#[test]
fn an_early_settlement_is_held_and_leaves_the_run_pending() {
    let image = image(Limits::default());
    let recorded = live(&image, PROMISES, &LIVE).deliveries;
    let (mut run, _) = replay(&image, PROMISES, recorded);
    let held = run.settle(CallId(2), Ok(NULL)).expect("hold");
    assert_eq!(
        held,
        Progress {
            calls: Vec::new(),
            state: State::Pending,
            unhandled: None,
        }
    );
    assert!(run.deliveries().is_empty());
}

#[test]
fn promise_all_with_reverse_delivery_replays_identically() {
    let image = image(Limits::default());
    let recorded = live(&image, ALL, &ALL_REVERSE);
    assert_eq!(
        fulfilled(&recorded.state)["order"],
        serde_json::json!(["c", "b", "a"])
    );
    let (run, progress) = replay(&image, ALL, recorded.deliveries.clone());
    assert_eq!(settle_all(run, progress, &ALL_FORWARD), recorded);
}

#[test]
fn unrecorded_settlements_wait_until_the_recording_is_exhausted() {
    let image = image(Limits::default());
    let (run, progress) = replay(&image, ALL, vec![delivery(0, 2, true)]);
    let outcome = settle_all(run, progress, &ALL_FORWARD);
    assert_eq!(
        fulfilled(&outcome.state)["order"],
        serde_json::json!(["c", "a", "b"])
    );
}

#[test]
fn a_run_continues_live_after_its_recording() {
    let image = image(Limits::default());
    let settlements = [(0, Ok(r#""A""#)), (1, Ok(r#""B""#))];
    let recorded = live(&image, SEQUENTIAL, &settlements);
    let (run, progress) = replay(&image, SEQUENTIAL, recorded.deliveries[..1].to_vec());
    assert_eq!(settle_all(run, progress, &settlements), recorded);
}

#[test]
fn a_contradicting_outcome_diverges_and_ends_the_run() {
    let image = image(Limits::default());
    let recorded = live(&image, ALL, &ALL_REVERSE).deliveries;
    let (mut run, _) = replay(&image, ALL, recorded);
    assert!(matches!(
        run.settle(CallId(0), Err(BOOM)),
        Err(Error::Divergence(Divergence::Outcome {
            seq: 2,
            call: CallId(0),
            recorded_ok: true,
        }))
    ));
    assert!(matches!(run.settle(CallId(2), Ok(NULL)), Err(Error::Ended)));
}

#[test]
fn a_recorded_call_the_script_never_starts_diverges() {
    let mut run = image(Limits::default())
        .replay(
            options(SEED),
            Recorder::default().host(),
            vec![delivery(0, NEVER_STARTED, true)],
        )
        .expect("replay");
    assert!(matches!(
        run.start(ALL),
        Err(Error::Divergence(Divergence::Unavailable {
            seq: 0,
            call: CallId(NEVER_STARTED),
        }))
    ));
}

#[test]
fn a_script_that_makes_fewer_calls_diverges() {
    let image = image(Limits::default());
    let recorded = live(&image, SEQUENTIAL, &[(0, Ok(r#""A""#)), (1, Ok(r#""B""#))]).deliveries;
    let (mut run, _) = replay(&image, SINGLE, recorded);
    assert!(matches!(
        run.settle(CallId(0), Ok(r#""A""#)),
        Err(Error::Divergence(Divergence::Unavailable {
            seq: 1,
            call: CallId(1),
        }))
    ));
}

#[test]
fn a_recording_with_a_gap_is_refused() {
    let replayed = image(Limits::default()).replay(
        options(SEED),
        Recorder::default().host(),
        vec![delivery(0, 0, true), delivery(2, 1, true)],
    );
    assert!(matches!(
        replayed,
        Err(Error::InvalidRecording { index: 1, seq: 2 })
    ));
}
