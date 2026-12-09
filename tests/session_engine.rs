//! A session engine as the `caudra` binary runs it: one process answering many requests, and a
//! fresh one after whatever ends it.
#![cfg(debug_assertions)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::cell::Cell;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::mpsc;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::thread;
use std::time::Duration;

use caudra_agent::engine::session::testing::{
    Answer, COMMAND, Counter, PANICKED, Refused, Request,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use caudra_agent::engine::session::testing::{ORPHANED, PARENT};
use caudra_agent::engine::session::{Launch, Session, SessionLimits};
use caudra_agent::engine::{EngineError, MEBIBYTE};
use test_case::test_case;
use wait_timeout::ChildExt;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const LIMITS: SessionLimits = SessionLimits {
    load: Duration::from_secs(30),
    memory: 512 * MEBIBYTE,
    lifetime_cpu: Duration::from_secs(3600),
};
const TIME: Duration = Duration::from_secs(30);
/// A deadline a stalled request reaches in a moment.
const SHORT: Duration = Duration::from_millis(200);
const SHORT_SECONDS: u64 = 1;
const START: i64 = 0;
const ADDED: i64 = 1;
const REQUESTS: i64 = 100;
const PART: &[u8] = b"a part that crosses both ways";
/// How long an engine may take to end once it should: far longer than it takes, even on a busy
/// machine.
const PROMPTLY: Duration = Duration::from_secs(10);
/// Starts the engine `$0 $1` in the background as the shell's child, told the shell is its
/// parent, with the shell's own input, and prints its process ID.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ORPHANING_SCRIPT: &str = "=$$ \"$0\" \"$1\" <&0 2>/dev/null & echo $!";
/// A process that is never this test's own.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const OTHER_PARENT: &str = "1";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const SMALL_MEBIBYTES: u64 = 256;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const PAST_SMALL: usize = 1024 * 1024 * 1024;

fn session(limits: SessionLimits) -> Session<Counter> {
    Session::new(Launch::Binary(PathBuf::from(BINARY)), limits)
}

fn never() -> bool {
    false
}

/// Calls `session` with `request` and `parts` within `time`, counting in `loads` each load it
/// needs.
fn call_with(
    session: &mut Session<Counter>,
    loads: &Cell<usize>,
    request: Request,
    parts: Vec<Vec<u8>>,
    time: Duration,
) -> Result<(Answer, Vec<Vec<u8>>), Refused> {
    let load = || {
        loads.set(loads.get() + 1);
        Ok((START, Vec::new()))
    };
    session.call(load, request, parts, time, &never)
}

fn call(
    session: &mut Session<Counter>,
    loads: &Cell<usize>,
    request: Request,
) -> Result<Answer, Refused> {
    call_with(session, loads, request, Vec::new(), TIME).map(|(answer, _)| answer)
}

fn pid(session: &mut Session<Counter>, loads: &Cell<usize>) -> u32 {
    match call(session, loads, Request::Pid) {
        Ok(Answer::Pid(pid)) => pid,
        answered => panic!("no process ID: {answered:?}"),
    }
}

#[test]
fn many_requests_share_one_loaded_process() {
    let mut session = session(LIMITS);
    let loads = Cell::new(0);
    let first = pid(&mut session, &loads);
    for count in 1..=REQUESTS {
        assert_eq!(
            call(&mut session, &loads, Request::Add(ADDED)),
            Ok(Answer::Total(START + count * ADDED))
        );
    }
    assert_eq!(pid(&mut session, &loads), first);
    assert_eq!(loads.get(), 1);
}

#[test]
fn parts_cross_both_ways() {
    let mut session = session(LIMITS);
    let loads = Cell::new(0);
    let parts = vec![PART.to_vec()];
    assert_eq!(
        call_with(&mut session, &loads, Request::Echo, parts.clone(), TIME),
        Ok((Answer::Echoed, parts))
    );
}

#[test]
fn a_request_past_its_deadline_is_refused_and_the_next_starts_afresh() {
    let mut session = session(LIMITS);
    let loads = Cell::new(0);
    call(&mut session, &loads, Request::Add(ADDED)).unwrap();
    let stalled = pid(&mut session, &loads);
    assert_eq!(
        call_with(&mut session, &loads, Request::Stall, Vec::new(), SHORT),
        Err(EngineError::TimeLimit(SHORT_SECONDS).into())
    );
    assert!(!session.loaded());
    assert_eq!(
        call(&mut session, &loads, Request::Add(ADDED)),
        Ok(Answer::Total(START + ADDED))
    );
    assert_ne!(pid(&mut session, &loads), stalled);
    assert_eq!(loads.get(), 2);
}

#[test]
fn a_panic_ends_the_process_and_the_next_request_starts_afresh() {
    let mut session = session(LIMITS);
    let loads = Cell::new(0);
    call(&mut session, &loads, Request::Add(ADDED)).unwrap();
    let panicked = pid(&mut session, &loads);
    assert_eq!(
        call(&mut session, &loads, Request::Panic),
        Err(EngineError::Failed(PANICKED.to_owned()).into())
    );
    assert_eq!(
        call(&mut session, &loads, Request::Add(ADDED)),
        Ok(Answer::Total(START + ADDED))
    );
    assert_ne!(pid(&mut session, &loads), panicked);
    assert_eq!(loads.get(), 2);
}

#[test_case(Duration::ZERO, START + ADDED, 2 ; "spent_starts_a_new_process")]
#[test_case(LIMITS.lifetime_cpu, START + 2 * ADDED, 1 ; "left_keeps_the_process")]
fn a_process_is_replaced_between_requests_once_its_cpu_time_is_spent(
    lifetime_cpu: Duration,
    total: i64,
    expected_loads: usize,
) {
    let mut session = session(SessionLimits {
        lifetime_cpu,
        ..LIMITS
    });
    let loads = Cell::new(0);
    call(&mut session, &loads, Request::Add(ADDED)).unwrap();
    assert_eq!(
        call(&mut session, &loads, Request::Add(ADDED)),
        Ok(Answer::Total(total))
    );
    assert_eq!(loads.get(), expected_loads);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_request_past_the_memory_cap_is_refused_and_the_next_starts_afresh() {
    let mut session = session(SessionLimits {
        memory: SMALL_MEBIBYTES * MEBIBYTE,
        ..LIMITS
    });
    let loads = Cell::new(0);
    call(&mut session, &loads, Request::Add(ADDED)).unwrap();
    assert_eq!(
        call(&mut session, &loads, Request::Grow(PAST_SMALL)),
        Err(EngineError::MemoryLimit(SMALL_MEBIBYTES).into())
    );
    assert_eq!(
        call(&mut session, &loads, Request::Add(ADDED)),
        Ok(Answer::Total(START + ADDED))
    );
}

#[test]
fn an_engine_whose_input_ends_exits() {
    let mut engine = Command::new(BINARY)
        .arg(COMMAND)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    drop(engine.stdin.take());
    let status = engine.wait_timeout(PROMPTLY).unwrap();
    assert!(status.is_some_and(|status| status.success()), "{status:?}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn an_engine_started_for_another_parent_exits_at_once() {
    let mut engine = Command::new(BINARY)
        .arg(COMMAND)
        .env(PARENT, OTHER_PARENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let status = engine.wait_timeout(PROMPTLY).unwrap();
    assert_eq!(status.and_then(|status| status.code()), Some(ORPHANED));
}

/// A shell starts the engine with this test's pipe for its input, which stays open, and exits:
/// the engine ends with it, and its output, which the shell's own shared, ends.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn an_engine_whose_parent_ends_ends_with_it() {
    let mut shell = Command::new("sh")
        .arg("-c")
        .arg(format!("{PARENT}{ORPHANING_SCRIPT}"))
        .args([BINARY, COMMAND])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _input = shell.stdin.take();
    let mut output = BufReader::new(shell.stdout.take().unwrap());
    let mut pid = String::new();
    output.read_line(&mut pid).unwrap();
    assert!(pid.trim().parse::<u32>().is_ok(), "{pid:?}");
    shell.wait().unwrap();
    let (ended, ends) = mpsc::channel();
    thread::spawn(move || {
        let _ = ended.send(output.read_to_end(&mut Vec::new()));
    });
    assert!(ends.recv_timeout(PROMPTLY).is_ok_and(|read| read.is_ok()));
}
