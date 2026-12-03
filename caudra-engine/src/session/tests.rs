use std::cell::Cell;

use test_case::test_case;

use super::testing::{Answer, Counter, PANICKED, Refused, Request};
use super::*;
use crate::MEBIBYTE;

const LIMITS: SessionLimits = SessionLimits {
    load: Duration::from_secs(30),
    memory: 512 * MEBIBYTE,
    lifetime_cpu: Duration::from_secs(3600),
};
/// A deadline a fake engine that never answers reaches in a moment.
#[cfg(unix)]
const SHORT: Duration = Duration::from_millis(200);
const START: i64 = 10;
const ADDED: i64 = 1;
const REQUESTS: i64 = 5;

fn never() -> bool {
    false
}

/// Calls `session` with `request`, counting in `loads` each load it needs.
fn call(
    session: &mut Session<Counter>,
    loads: &Cell<usize>,
    request: Request,
    time: Duration,
) -> Result<Answer, Refused> {
    let load = || {
        loads.set(loads.get() + 1);
        Ok((START, Vec::new()))
    };
    session
        .call(load, request, Vec::new(), time, &never)
        .map(|(answer, _)| answer)
}

#[test]
fn requests_in_process_share_what_was_loaded() {
    let mut session = Session::<Counter>::new(Launch::InProcess, LIMITS);
    let loads = Cell::new(0);
    for count in 1..=REQUESTS {
        assert_eq!(
            call(&mut session, &loads, Request::Add(ADDED), LIMITS.load),
            Ok(Answer::Total(START + count * ADDED))
        );
    }
    assert_eq!(loads.get(), 1);
}

#[test]
fn a_panic_in_process_drops_the_state_and_the_next_request_loads_again() {
    let mut session = Session::<Counter>::new(Launch::InProcess, LIMITS);
    let loads = Cell::new(0);
    call(&mut session, &loads, Request::Add(ADDED), LIMITS.load).unwrap();
    assert_eq!(
        call(&mut session, &loads, Request::Panic, LIMITS.load),
        Err(EngineError::Failed(PANICKED.to_owned()).into())
    );
    assert!(!session.loaded());
    assert_eq!(
        call(&mut session, &loads, Request::Add(ADDED), LIMITS.load),
        Ok(Answer::Total(START + ADDED))
    );
    assert_eq!(loads.get(), 2);
}

#[test]
fn a_refused_load_starts_nothing() {
    let mut session = Session::<Counter>::new(Launch::InProcess, LIMITS);
    let refused = Refused(UNREADABLE_REQUEST.to_owned());
    let answered = session.call(
        || Err(refused.clone()),
        Request::Add(ADDED),
        Vec::new(),
        LIMITS.load,
        &never,
    );
    assert_eq!(answered.map(|(answer, _)| answer), Err(refused));
    assert!(!session.loaded());
}

#[test_case(Counter::SPEC.frame.max_head_bytes + 1, 0, Counter::SPEC.frame.max_head_bytes ; "a_head_past_its_bound")]
#[test_case(1, Counter::SPEC.frame.max_frame_bytes, Counter::SPEC.frame.max_frame_bytes ; "parts_past_the_frame")]
fn a_request_past_the_frame_is_refused_before_it_is_sent(head: usize, part: usize, limit: usize) {
    let layout = &Counter::SPEC.frame;
    let refused = oversize(layout, &vec![b' '; head], &[vec![0; part]]);
    assert!(
        matches!(refused, Some(EngineError::TooLarge { limit: refused, .. }) if refused == limit as u64),
        "{refused:?}"
    );
}

#[test]
fn a_request_within_the_frame_is_sent() {
    assert_eq!(oversize(&Counter::SPEC.frame, b"{}", &[vec![0; 1]]), None);
}

#[test_case(Duration::from_millis(1), 1 ; "part_of_a_second")]
#[test_case(Duration::from_secs(2), 2 ; "whole_seconds")]
fn a_deadline_names_its_seconds_rounded_up(time: Duration, seconds: u64) {
    assert_eq!(whole_seconds(time), seconds);
}

/// Fake engines that misbehave, as shell scripts that read the request and then act.
#[cfg(unix)]
mod misbehaving {
    use super::*;

    const SHELL: &str = "sh";
    /// Reads its input to the end, while the shell holds its output open.
    const SILENT: &str = "cat >/dev/null";
    const GARBLED: &str = "printf 'not a frame'; cat >/dev/null";
    /// Ends its output and goes on reading its input.
    const OUTPUT_CLOSED: &str = "exec cat >/dev/null";
    const EXITED: &str = "exit 3";

    fn script(script: &str) -> Command {
        let mut command = Command::new(SHELL);
        command.args(["-c", script]);
        command
    }

    fn silent() -> Command {
        script(SILENT)
    }

    fn garbled() -> Command {
        script(GARBLED)
    }

    fn exited() -> Command {
        script(EXITED)
    }

    fn output_closed() -> Command {
        script(OUTPUT_CLOSED)
    }

    fn loaded(program: fn() -> Command, load: Duration) -> Result<(), Refused> {
        let limits = SessionLimits { load, ..LIMITS };
        let mut session = Session::<Counter>::new(Launch::Program(program), limits);
        let readied = session.ready(|| Ok((START, Vec::new())), &never);
        assert!(!session.loaded());
        readied
    }

    #[test]
    fn an_engine_silent_past_its_deadline_is_refused_at_the_deadline() {
        let started = Instant::now();
        assert_eq!(
            loaded(silent, SHORT),
            Err(EngineError::TimeLimit(whole_seconds(SHORT)).into())
        );
        assert!(started.elapsed() < LIMITS.load, "{:?}", started.elapsed());
    }

    #[test]
    fn an_engine_that_writes_no_frame_is_refused() {
        assert_eq!(
            loaded(garbled, LIMITS.load),
            Err(EngineError::Failed(FrameError::Malformed.to_string()).into())
        );
    }

    #[test]
    fn an_engine_that_exits_unanswered_is_refused_with_how_it_ended() {
        let Err(Refused(why)) = loaded(exited, LIMITS.load) else {
            panic!("an engine that exited loaded");
        };
        let unanswered = EngineError::Failed(FrameError::Missing.to_string()).to_string();
        assert!(why.starts_with(&unanswered), "{why}");
    }

    /// It is killed a moment after its output ends, long before the deadline.
    #[test]
    fn an_engine_that_ends_its_output_but_runs_on_is_refused_promptly() {
        let started = Instant::now();
        let Err(Refused(why)) = loaded(output_closed, LIMITS.load) else {
            panic!("an engine that wrote nothing loaded");
        };
        let unanswered = EngineError::Failed(FrameError::Missing.to_string()).to_string();
        assert!(why.starts_with(&unanswered), "{why}");
        assert!(started.elapsed() < LIMITS.load, "{:?}", started.elapsed());
    }

    #[test]
    fn a_stopped_request_is_cancelled() {
        let mut session = Session::<Counter>::new(Launch::Program(silent), LIMITS);
        let readied = session.ready(|| Ok((START, Vec::new())), &|| true);
        assert_eq!(readied, Err(EngineError::Cancelled.into()));
    }
}
