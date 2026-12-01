use test_case::test_case;

use super::{HOOKED_PRELUDE, REASON, RUNTIME, Recorder, SEED, image, start};
use crate::{CALL_AFTER_SETTLING, CallId, Image, Limits, Progress, State, Termination, Unhandled};

/// What the hooked prelude's `describe` makes of a call rejected with [`REASON`].
const DESCRIBED_REASON: &str = r#"described {"rejected":"boom"}"#;
const LATE: &str = r#"host("late"); return 1;"#;
const LATE_CATCH: &str = r#"
const late = host("late");
await host("first");
late.catch(() => {});
return 1;
"#;
const REJECTED_IN_ANOTHER_RUN: &str = r#"Promise.reject("other"); return 2;"#;
const DESCRIBED_OTHER: &str = r#"described "other""#;
/// Rejections the guest describes; it only counts the rest.
const SHOWN: usize = 32;
const REJECTIONS: usize = 40;
/// The most bytes of one description.
const MAX_REASON_BYTES: usize = 4 << 10;
const LONG: &str = r#"Promise.reject("x".repeat(10000)); return 1;"#;
const GETTER_CALLS: &str =
    r#"Promise.reject({ get sneak() { host("sneak"); return 1; } }); return 1;"#;
const GETTER_LOGS: &str =
    r#"Promise.reject({ get sneak() { log("sneak"); return 1; } }); return 1;"#;
const ONE: &str = "1";
/// What the hooked prelude's `result` makes of a script that returned 1.
const RETURNED_ONE: &str = r#"{"result":1}"#;

fn hooked() -> Image {
    Image::prepare(&RUNTIME, HOOKED_PRELUDE, Limits::default()).expect("prepare")
}

fn reported(reasons: &[&str]) -> Option<Unhandled> {
    Some(Unhandled {
        reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
        more: 0,
    })
}

#[test]
fn a_call_that_rejects_after_the_script_returned_is_reported_once_it_settles() {
    let (mut run, progress) = start(&hooked(), SEED, LATE, Recorder::default().host());
    assert_eq!(
        progress.state,
        State::Fulfilled(Some(RETURNED_ONE.to_owned()))
    );
    assert_eq!(progress.unhandled, None);
    let progress = run.settle(CallId(0), Err(REASON)).expect("settle");
    assert_eq!(progress.unhandled, reported(&[DESCRIBED_REASON]));
}

#[test]
fn a_rejection_caught_later_is_not_reported() {
    let (mut run, _) = start(&hooked(), SEED, LATE_CATCH, Recorder::default().host());
    run.settle(CallId(0), Err(REASON)).expect("settle late");
    let progress = run.settle(CallId(1), Ok(ONE)).expect("settle first");
    assert_eq!(
        progress.state,
        State::Fulfilled(Some(RETURNED_ONE.to_owned()))
    );
    assert_eq!(progress.unhandled, reported(&[]));
}

#[test_case("throw new Error('x');" ; "thrown")]
#[test_case(r#"await host("a"); return 1;"# ; "awaited_call")]
#[test_case("return (;" ; "syntax_error")]
fn the_scripts_own_rejection_is_its_result_and_not_unhandled(source: &str) {
    let (mut run, progress) = start(&hooked(), SEED, source, Recorder::default().host());
    let Progress {
        state, unhandled, ..
    } = match progress.calls.is_empty() {
        true => progress,
        false => run.settle(CallId(0), Err(REASON)).expect("settle"),
    };
    assert!(matches!(state, State::Rejected(_)));
    assert_eq!(unhandled, reported(&[]));
}

#[test]
fn two_restores_of_one_image_track_rejections_apart() {
    let image = hooked();
    let (mut first, started) = start(&image, SEED, LATE, Recorder::default().host());
    assert_eq!(started.unhandled, None);
    let (_, second) = start(
        &image,
        SEED,
        REJECTED_IN_ANOTHER_RUN,
        Recorder::default().host(),
    );
    let first = first.settle(CallId(0), Err(REASON)).expect("settle");
    assert_eq!(second.unhandled, reported(&[DESCRIBED_OTHER]));
    assert_eq!(first.unhandled, reported(&[DESCRIBED_REASON]));
}

/// Describing a rejection reason runs its getters after the script settled, when nothing would
/// journal a call: one that calls the host ends the run, and no call is issued or answered.
#[test_case(image(Limits::default()), GETTER_CALLS ; "default_description")]
#[test_case(hooked(), GETTER_CALLS ; "describe_hook")]
#[test_case(image(Limits::default()), GETTER_LOGS ; "a_synchronous_call")]
fn a_getter_that_calls_the_host_while_described_ends_the_run(image: Image, source: &str) {
    let recorder = Recorder::default();
    let (run, progress) = start(&image, SEED, source, recorder.host());
    assert!(recorder.logs().is_empty(), "{:?}", recorder.logs());
    assert_eq!(
        (progress.state, progress.unhandled, progress.calls.len()),
        (
            State::Terminated(Termination::Host(CALL_AFTER_SETTLING.to_owned())),
            None,
            0
        )
    );
    assert_eq!(run.calls_made(), 0);
}

#[test]
fn past_the_cap_rejections_are_only_counted() {
    let many = format!("for (let i = 0; i < {REJECTIONS}; i++) Promise.reject(i); return 1;");
    let (_, progress) = start(
        &image(Limits::default()),
        SEED,
        &many,
        Recorder::default().host(),
    );
    let reasons: Vec<String> = (0..SHOWN).map(|index| index.to_string()).collect();
    assert_eq!(
        progress.unhandled,
        Some(Unhandled {
            reasons,
            more: REJECTIONS - SHOWN,
        })
    );
}

#[test]
fn a_long_reason_is_cut() {
    let (_, progress) = start(
        &image(Limits::default()),
        SEED,
        LONG,
        Recorder::default().host(),
    );
    let unhandled = progress.unhandled.expect("read at the end");
    assert_eq!(unhandled.reasons.len(), 1);
    assert_eq!(unhandled.reasons[0].len(), MAX_REASON_BYTES);
}
