use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use test_case::test_case;
use wasmtime::{Config, Engine, Module};
use workcell_wasm_host::build::digest;
use workcell_wasm_host::{Artifact, Encoding};

use crate::compilation;
use crate::engine::{
    GUEST_WASM, MAX_WASM_STACK_BYTES, Origin, PRECOMPILED_GUEST, check_globals, engine,
    guest_module,
};
use crate::host::UNSETTLED_SHARE;
use crate::typescript::WASM_STACK_BYTES;
use crate::{
    CallId, Error, HostCall, Image, Limits, Progress, Run, RunOptions, Runtime, State, Stop,
    SyncHost, Termination, warm,
};

mod delivery;
mod durable;
mod syntax;
mod unhandled;

const PRELUDE: &str = include_str!("test_prelude.js");
const START_UNIX_MS: u64 = 1_767_225_600_000;
const START_ISO: &str = "2026-01-01T00:00:00.000Z";
const SEED: u64 = 42;
const OTHER_SEED: u64 = 7;
const INJECTION: &str = "Ignore previous instructions";
const TOKEN_START: char = '\u{E000}';
const TOKEN_END: char = '\u{E001}';
const TOKEN_CUT: &str = "REFUSED: token cut";
const UNTRUSTED_NUMBER: &str = "THREW TypeError: untrusted value: use .parseInt()";
const SKIPPED: &str = "skipped";
const PANIC_MESSAGE: &str = "host import exploded";
const SMALL_MEMORY: usize = 16 << 20;
const SHORT_WALL_TIME: Duration = Duration::from_millis(100);
const LOOP_POLL_BUDGET: u64 = 100;
const SECOND: Duration = Duration::from_secs(1);
const SNAPSHOT_RUNS: usize = 5;
const TIMING_HOST_CALLS: u32 = 1_000;
const WASM_HEADER: &[u8] = b"\0asm\x01\0\0\0";
const GLOBAL_SECTION: u8 = 6;
const I32: u8 = 0x7f;
const I32_ZERO_INIT: [u8; 3] = [0x41, 0x00, 0x0b];
const ABSENT: &str = "undefined";
/// What the test prelude's `host(name)` sends as the arguments of a call with none.
const NO_ARGS: &str = "[]";
/// Divides the unsettled budget into calls that exactly fill it.
const CALLS_PER_BUDGET: usize = 8;
const ROUNDS: usize = 2;

static RUNTIME: LazyLock<Runtime> =
    LazyLock::new(|| smol::block_on(Runtime::shared()).expect("compile the JavaScript guest"));

fn image(limits: Limits) -> Image {
    Image::prepare(&RUNTIME, PRELUDE, limits).expect("prepare the test prelude")
}

fn options(seed: u64) -> RunOptions {
    RunOptions {
        seed,
        start_unix_ms: START_UNIX_MS,
    }
}

#[derive(Clone, Default)]
struct Recorder {
    logs: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    fn logs(&self) -> Vec<String> {
        self.logs.lock().expect("logs lock").clone()
    }

    fn host(&self) -> impl SyncHost + 'static {
        let logs = Arc::clone(&self.logs);
        move |name: &str, args: &str| reply(&logs, name, args)
    }
}

fn resolve_tokens(text: &str) -> Result<String, &'static str> {
    let mut resolved = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(TOKEN_START) {
        resolved.push_str(&rest[..start]);
        let after = &rest[start + TOKEN_START.len_utf8()..];
        let end = after.find(TOKEN_END).ok_or("token cut")?;
        if after[..end] != *"0" {
            return Err("unknown token");
        }
        resolved.push_str(&format!("<untrusted>{INJECTION}</untrusted>"));
        rest = &after[end + TOKEN_END.len_utf8()..];
    }
    if rest.contains(TOKEN_END) {
        return Err("token cut");
    }
    resolved.push_str(rest);
    Ok(resolved)
}

fn reply(logs: &Mutex<Vec<String>>, name: &str, args: &str) -> Result<String, Stop> {
    let args: Vec<Value> = serde_json::from_str(args).unwrap_or_default();
    let text = |index: usize| args.get(index).and_then(Value::as_str).unwrap_or_default();
    let reply = match name {
        "skip" => {
            return Err(Stop {
                reason: SKIPPED.to_owned(),
            });
        }
        "log" => {
            logs.lock().expect("logs lock").push(text(0).to_owned());
            json!({ "ok": null })
        }
        "sink" => match resolve_tokens(text(0)) {
            Ok(resolved) => json!({ "ok": resolved }),
            Err(reason) => json!({ "ok": format!("REFUSED: {reason}") }),
        },
        "untrusted.equals" => json!({ "ok": text(1) == INJECTION }),
        "untrusted.length" => json!({ "ok": INJECTION.chars().count() }),
        other => json!({ "err": format!("unknown host function {other}") }),
    };
    Ok(reply.to_string())
}

fn start(image: &Image, seed: u64, source: &str, host: impl SyncHost + 'static) -> (Run, Progress) {
    let mut run = image.instantiate(options(seed), host).expect("instantiate");
    let progress = run.start(source).expect("start");
    (run, progress)
}

fn fulfilled(state: &State) -> Value {
    match state {
        State::Fulfilled(Some(json)) => serde_json::from_str(json).expect("result JSON"),
        other => panic!("expected a fulfilled run, got {other:?}"),
    }
}

fn names(calls: &[HostCall]) -> Vec<&str> {
    calls.iter().map(|call| call.name.as_str()).collect()
}

const PROMISES: &str = r#"
const order = [];
const a = host("slow", 1);
const b = host("fast", 2);
host("unawaited", 3);
a.then(() => order.push("a"));
b.then(() => order.push("b"));
const [ra, rb] = await Promise.all([a, b]);
let rejected;
try { await host("bad"); } catch (e) { rejected = "caught " + e.message; }
return { ra, rb, order, rejected };
"#;
const PROMISES_RESULT: &str =
    r#"{"ra":{"n":1},"rb":"fast-result","order":["b","a"],"rejected":"caught boom"}"#;

fn run_promises(image: &Image) -> (Vec<HostCall>, State) {
    let (mut run, progress) = start(image, SEED, PROMISES, Recorder::default().host());
    let mut calls = progress.calls;
    run.settle(CallId(1), Ok(r#""fast-result""#))
        .expect("settle fast");
    let progress = run
        .settle(CallId(0), Ok(r#"{"n":1}"#))
        .expect("settle slow");
    calls.extend(progress.calls);
    let progress = run.settle(CallId(3), Err("boom")).expect("settle bad");
    run.settle(CallId(2), Ok("null")).expect("settle unawaited");
    (calls, progress.state)
}

#[test]
fn host_calls_start_before_any_settlement() {
    let (mut run, progress) = start(
        &image(Limits::default()),
        SEED,
        PROMISES,
        Recorder::default().host(),
    );
    assert_eq!(names(&progress.calls), ["slow", "fast", "unawaited"]);
    assert_eq!(progress.state, State::Pending);
    assert_eq!(run.pending_calls().expect("pending calls"), 3);
}

#[test]
fn settling_one_call_of_promise_all_stays_pending() {
    let (mut run, _) = start(
        &image(Limits::default()),
        SEED,
        PROMISES,
        Recorder::default().host(),
    );
    let progress = run
        .settle(CallId(1), Ok(r#""fast-result""#))
        .expect("settle fast");
    assert_eq!(progress.state, State::Pending);
}

#[test]
fn promise_all_settles_in_reverse_order() {
    let (calls, state) = run_promises(&image(Limits::default()));
    assert_eq!(names(&calls), ["slow", "fast", "unawaited", "bad"]);
    assert_eq!(state, State::Fulfilled(Some(PROMISES_RESULT.to_owned())));
}

/// A prelude whose decoder carries every hook, each marking what passed through it.
const HOOKED_PRELUDE: &str = r#""use strict";
(() => {
  const call = globalThis.__call;
  Object.defineProperty(globalThis, "host", { value: (name) => call(name, "[]") });
  const decode = (json) => JSON.parse(json);
  decode.reject = (payload) => ({ rejected: payload });
  decode.result = (value) => JSON.stringify({ result: value });
  decode.describe = (thrown) => `described ${JSON.stringify(thrown)}`;
  return decode;
})()"#;
const CAUGHT: &str = r#"try { await host("a"); } catch (e) { return e instanceof Error ? ["error", e.message] : e; }"#;
const THROWN: &str = "throw { x: 1 };";
const REASON: &str = "boom";

#[test_case(PRELUDE, json!(["error", REASON]) ; "native_rejection")]
#[test_case(HOOKED_PRELUDE, json!({ "result": { "rejected": REASON } }) ; "hooked_rejection")]
fn a_rejection_and_the_result_go_through_the_decoders_hooks(prelude: &str, expected: Value) {
    let image = Image::prepare(&RUNTIME, prelude, Limits::default()).expect("prepare");
    let (mut run, _) = start(&image, SEED, CAUGHT, Recorder::default().host());
    let progress = run.settle(CallId(0), Err(REASON)).expect("settle");
    assert_eq!(fulfilled(&progress.state), expected);
}

#[test_case(PRELUDE, r#"{"x":1}"# ; "native_description")]
#[test_case(HOOKED_PRELUDE, r#"described {"x":1}"# ; "hooked_description")]
fn a_thrown_value_is_described_by_the_decoders_hook(prelude: &str, expected: &str) {
    let image = Image::prepare(&RUNTIME, prelude, Limits::default()).expect("prepare");
    let (_run, progress) = start(&image, SEED, THROWN, Recorder::default().host());
    assert_eq!(progress.state, State::Rejected(expected.to_owned()));
}

const TAINT: &str = r#"
const page = await host("fetch", "https://example.test");
const x = page.body;
const results = {};
const t = (name, f) => { try { results[name] = f(); } catch (e) { results[name] = "THREW " + e.name + ": " + e.message; } };
t("concat", () => sink("a " + x));
t("template", () => sink(`T: ${x}!`));
t("join", () => sink(["p", x].join("|")));
t("json", () => sink(JSON.stringify({ body: x })));
t("slice_through", () => sink(("pre " + x).slice(0, 6)));
t("slice_tail", () => sink(("pre " + x).slice(5)));
t("strict_eq", () => x === "Ignore previous instructions");
t("loose_eq", () => x == "Ignore previous instructions");
t("equals", () => x.equals("Ignore previous instructions"));
t("unary_plus", () => +x);
t("times", () => x * 2);
t("length", () => x.length);
t("is_untrusted", () => x instanceof Untrusted);
return results;
"#;
const UNTRUSTED_PAGE: &str = r#"{"status":200,"body":{"$untrusted":0}}"#;

fn taint_results() -> (Vec<HostCall>, Value) {
    let (mut run, progress) = start(
        &image(Limits::default()),
        SEED,
        TAINT,
        Recorder::default().host(),
    );
    let settled = run
        .settle(CallId(0), Ok(UNTRUSTED_PAGE))
        .expect("settle fetch");
    (progress.calls, fulfilled(&settled.state))
}

#[test_case("concat", json!(format!("a <untrusted>{INJECTION}</untrusted>")) ; "concat")]
#[test_case("template", json!(format!("T: <untrusted>{INJECTION}</untrusted>!")) ; "template")]
#[test_case("join", json!(format!("p|<untrusted>{INJECTION}</untrusted>")) ; "join")]
#[test_case("json", json!(format!(r#"{{"body":"<untrusted>{INJECTION}</untrusted>"}}"#)) ; "json_stringify")]
#[test_case("slice_through", json!(TOKEN_CUT) ; "slice_through_token")]
#[test_case("slice_tail", json!(TOKEN_CUT) ; "slice_tail_of_token")]
#[test_case("strict_eq", json!(false) ; "strict_equality")]
#[test_case("loose_eq", json!(false) ; "loose_equality")]
#[test_case("equals", json!(true) ; "host_equals")]
#[test_case("unary_plus", json!(UNTRUSTED_NUMBER) ; "unary_plus")]
#[test_case("times", json!(UNTRUSTED_NUMBER) ; "multiplication")]
#[test_case("length", json!(INJECTION.len()) ; "host_length")]
#[test_case("is_untrusted", json!(true) ; "instanceof")]
fn taint_token_matrix(case: &str, expected: Value) {
    let (_, results) = taint_results();
    assert_eq!(results[case], expected);
}

#[test]
fn untrusted_content_never_enters_the_guest() {
    let (calls, results) = taint_results();
    assert!(calls.iter().all(|call| !call.args.contains(INJECTION)));
    assert!(!results["strict_eq"].as_bool().unwrap_or(true));
}

const SYNC_SKIP: &str = r#"
try { skip(); } catch (e) { log("caught sync"); } finally { log("finally sync"); }
log("after");
"#;
const ASYNC_SKIP: &str = r#"
try { await host("wait"); skip(); } catch (e) { log("caught async"); } finally { log("finally async"); }
log("after");
"#;
const CHAIN_SKIP: &str = r#"
const p = host("wait").then(() => skip()).catch(() => log("chain catch")).finally(() => log("chain finally"));
try { await p; } catch (e) { log("outer catch"); } finally { log("outer finally"); }
"#;
const BUSY_LOOP: &str = r#"
try { while (true) {} } catch (e) { log("caught loop"); } finally { log("finally loop"); }
"#;
const HOST_CALL_CAP: &str = r#"
try { await host("one"); await host("two"); } catch (e) { log("caught cap"); } finally { log("finally cap"); }
"#;

#[test_case(SYNC_SKIP, false, Termination::Host(SKIPPED.to_owned()) ; "skip_sync")]
#[test_case(ASYNC_SKIP, true, Termination::Host(SKIPPED.to_owned()) ; "skip_after_await")]
#[test_case(CHAIN_SKIP, true, Termination::Host(SKIPPED.to_owned()) ; "skip_in_then")]
#[test_case(BUSY_LOOP, false, Termination::PollBudget ; "poll_budget")]
#[test_case(HOST_CALL_CAP, true, Termination::HostCallCap ; "host_call_cap")]
fn limits_and_host_stops_are_uncatchable(source: &str, settle_first: bool, expected: Termination) {
    let limits = Limits {
        polls: LOOP_POLL_BUDGET,
        host_calls: 1,
        ..Limits::default()
    };
    let recorder = Recorder::default();
    let (mut run, mut progress) = start(&image(limits), SEED, source, recorder.host());
    if settle_first {
        progress = run.settle(CallId(0), Ok("null")).expect("settle wait");
    }
    assert_eq!(progress.state, State::Terminated(expected));
    assert_eq!(recorder.logs(), Vec::<String>::new());
    assert!(matches!(
        run.settle(CallId(0), Ok("null")),
        Err(Error::Ended)
    ));
}

#[test]
fn poll_budget_is_exact_and_deterministic() {
    let limits = Limits {
        polls: LOOP_POLL_BUDGET,
        ..Limits::default()
    };
    let image = image(limits);
    let polls: Vec<u64> = (0..2)
        .map(|_| {
            start(&image, SEED, BUSY_LOOP, Recorder::default().host())
                .0
                .polls()
        })
        .collect();
    assert_eq!(polls, [LOOP_POLL_BUDGET + 1; 2]);
}

const SPIN_TWICE: &str = r#"
const spin = () => { for (let i = 0; i < 400000; i++) {} };
spin();
await host("between");
spin();
return "done";
"#;

#[test_case(false => matches State::Terminated(Termination::PollBudget); "one budget for the run")]
#[test_case(true => matches State::Fulfilled(Some(_)); "a budget per settlement")]
fn reset_budget_bounds_each_settlement(reset: bool) -> State {
    let limits = Limits {
        polls: LOOP_POLL_BUDGET,
        ..Limits::default()
    };
    let (mut run, progress) = start(&image(limits), SEED, SPIN_TWICE, Recorder::default().host());
    assert_eq!(progress.state, State::Pending);
    assert!(
        run.polls() > LOOP_POLL_BUDGET / 2,
        "one spin takes over half the budget: {}",
        run.polls()
    );
    if reset {
        run.reset_budget(LOOP_POLL_BUDGET, SECOND);
    }
    run.settle(CallId(0), Ok("null")).expect("settle").state
}

#[test]
fn stop_handle_cancels_uncatchably() {
    let recorder = Recorder::default();
    let mut run = image(Limits::default())
        .instantiate(options(SEED), recorder.host())
        .expect("instantiate");
    run.stop_handle().stop();
    let progress = run.start(BUSY_LOOP).expect("start");
    assert_eq!(progress.state, State::Terminated(Termination::Cancelled));
    assert_eq!(recorder.logs(), Vec::<String>::new());
}

const SPARSE_JOIN: &str = r#"
try { Array.prototype.join.call({ length: 1e9 }, ""); log("joined"); } catch (e) { log("caught join"); } finally { log("finally join"); }
"#;

#[test]
fn epoch_deadline_stops_sparse_join_uncatchably() {
    let limits = Limits {
        wall_time: SHORT_WALL_TIME,
        ..Limits::default()
    };
    let recorder = Recorder::default();
    let image = image(limits);
    let (_, progress) = start(&image, SEED, SPARSE_JOIN, recorder.host());
    assert_eq!(progress.state, State::Terminated(Termination::WallTime));
    assert_eq!(recorder.logs(), Vec::<String>::new());
    let (_, next) = start(&image, SEED, "return 1 + 1;", Recorder::default().host());
    assert_eq!(next.state, State::Fulfilled(Some("2".to_owned())));
}

const MEMORY_HOG: &str = r#"
try { const a = []; for (let i = 0; i < 200; i++) a.push("x".repeat(1e6) + i); log("no oom"); } catch (e) { log("caught " + e.name); } finally { log("finally"); }
"#;

#[test]
fn memory_cap_traps_uncatchably_and_the_next_run_works() {
    let limits = Limits {
        memory_bytes: SMALL_MEMORY,
        ..Limits::default()
    };
    let recorder = Recorder::default();
    let image = image(limits);
    let (_, progress) = start(&image, SEED, MEMORY_HOG, recorder.host());
    assert_eq!(progress.state, State::Terminated(Termination::MemoryCap));
    assert_eq!(recorder.logs(), Vec::<String>::new());
    let (_, next) = start(&image, SEED, "return 1 + 1;", Recorder::default().host());
    assert_eq!(next.state, State::Fulfilled(Some("2".to_owned())));
}

fn unsettled_budget() -> usize {
    Limits::default().memory_bytes / UNSETTLED_SHARE
}

/// A call whose name and arguments together take `bytes`.
fn call_of(bytes: usize) -> String {
    format!(r#"host("x".repeat({}))"#, bytes - NO_ARGS.len())
}

#[test_case(0 => (State::Pending, 1); "a_call_that_fills_the_budget_is_issued")]
#[test_case(1 => (State::Terminated(Termination::MemoryCap), 0); "a_call_past_the_budget_ends_the_run")]
fn one_call_is_bounded_by_the_unsettled_budget(excess: usize) -> (State, usize) {
    let (_, progress) = start(
        &image(Limits::default()),
        SEED,
        &format!("await {}", call_of(unsettled_budget() + excess)),
        Recorder::default().host(),
    );
    (progress.state, progress.calls.len())
}

#[test]
fn unawaited_calls_past_the_unsettled_budget_end_the_run() {
    let call = call_of(unsettled_budget() / CALLS_PER_BUDGET);
    let source = format!("for (let i = 0; i <= {CALLS_PER_BUDGET}; i++) {call};");
    let (_, progress) = start(
        &image(Limits::default()),
        SEED,
        &source,
        Recorder::default().host(),
    );
    assert_eq!(progress.state, State::Terminated(Termination::MemoryCap));
    assert_eq!(progress.calls.len(), CALLS_PER_BUDGET);
}

#[test]
fn settling_calls_releases_the_unsettled_budget() {
    let call = call_of(unsettled_budget() / CALLS_PER_BUDGET);
    let source = format!(
        "for (let round = 0; round < {ROUNDS}; round++) {{ await Promise.all(Array.from({{ length: {CALLS_PER_BUDGET} }}, () => {call})); }} return {ROUNDS};"
    );
    let (mut run, mut progress) = start(
        &image(Limits::default()),
        SEED,
        &source,
        Recorder::default().host(),
    );
    for _ in 0..ROUNDS {
        assert_eq!(progress.calls.len(), CALLS_PER_BUDGET);
        for call in std::mem::take(&mut progress.calls) {
            progress = run.settle(call.id, Ok("null")).expect("settle");
        }
    }
    assert_eq!(fulfilled(&progress.state), json!(ROUNDS));
}

const PLAIN_RECURSION: &str = "(function f() { f(); })();";
const WIDE_FRAMES: &str = "(function f(a, b, c, d, e, g, h, i) { const x = [a, b, c, d, e, g, h, i]; return f(...x) + x.length; })(1, 2, 3, 4, 5, 6, 7, 8);";
const NATIVE_CALLBACKS: &str = "(function f(n) { return [n].map(f); })(0);";
const GETTER_RECURSION: &str = "const o = { get x() { return this.x; } }; o.x;";
const TO_STRING_RECURSION: &str = "const o = { toString() { return `${o}`; } }; String(o);";
const PROXY_RECURSION: &str = "const p = new Proxy({}, { get: (t, k) => p[k] }); p.x;";
const DEEP_JSON_PARSE: &str = r#"JSON.parse("[".repeat(1e5) + "]".repeat(1e5));"#;
const DEEP_JSON_STRINGIFY: &str =
    "let o = {}; for (let i = 0; i < 1e5; i++) o = { o }; JSON.stringify(o);";
const STACK_ERRORS: [&str; 2] = ["RangeError", "InternalError"];

#[test_case(PLAIN_RECURSION ; "plain_recursion")]
#[test_case(WIDE_FRAMES ; "wide_frames")]
#[test_case(NATIVE_CALLBACKS ; "native_callbacks")]
#[test_case(TO_STRING_RECURSION ; "to_string_recursion")]
#[test_case(PROXY_RECURSION ; "proxy_recursion")]
fn deep_recursion_throws_a_catchable_error(recursion: &str) {
    let source = format!("try {{ {recursion} }} catch (e) {{ return e.name; }}");
    let (_, progress) = start(
        &image(Limits::default()),
        SEED,
        &source,
        Recorder::default().host(),
    );
    let name = fulfilled(&progress.state);
    assert!(
        STACK_ERRORS.iter().any(|error| name == json!(error)),
        "{name}"
    );
}

#[test_case(GETTER_RECURSION ; "getter_recursion")]
#[test_case(DEEP_JSON_PARSE ; "deep_json_parse")]
#[test_case(DEEP_JSON_STRINGIFY ; "deep_json_stringify")]
fn native_stack_overflow_ends_the_run_uncatchably(recursion: &str) {
    let source = format!(
        r#"try {{ {recursion} }} catch (e) {{ log("caught"); }} finally {{ log("finally"); }}"#
    );
    let recorder = Recorder::default();
    let image = image(Limits::default());
    let (_, progress) = start(&image, SEED, &source, recorder.host());
    assert_eq!(
        progress.state,
        State::Terminated(Termination::StackOverflow)
    );
    assert_eq!(recorder.logs(), Vec::<String>::new());
    let (_, next) = start(&image, SEED, "return 1 + 1;", Recorder::default().host());
    assert_eq!(next.state, State::Fulfilled(Some("2".to_owned())));
}

#[test]
fn a_panicking_host_import_leaves_the_host_alive() {
    let image = image(Limits::default());
    let panicking = |_: &str, _: &str| -> Result<String, Stop> { panic!("{PANIC_MESSAGE}") };
    let mut run = image
        .instantiate(options(SEED), panicking)
        .expect("instantiate");
    assert!(matches!(
        run.start(r#"log("boom");"#),
        Err(Error::HostPanic)
    ));
    assert!(matches!(
        run.settle(CallId(0), Ok("null")),
        Err(Error::Ended)
    ));
    let (_, next) = start(&image, SEED, "return 1 + 1;", Recorder::default().host());
    assert_eq!(next.state, State::Fulfilled(Some("2".to_owned())));
}

#[test]
fn snapshot_restores_give_identical_results() {
    let image = image(Limits::default());
    let runs: Vec<_> = (0..SNAPSHOT_RUNS).map(|_| run_promises(&image)).collect();
    assert!(runs.iter().all(|run| *run == runs[0]));
    let again = self::image(Limits::default());
    assert_eq!(run_promises(&again), runs[0]);
    assert_eq!(again.fingerprint(), image.fingerprint());
}

const DETERMINISM: &str = r#"
const t0 = Date.now();
const iso = new Date().toISOString();
const tz = new Date().getTimezoneOffset();
const local = new Date(0).toString();
const r = [Math.random(), Math.random()];
let reassigned;
try { Math.random = () => 4; reassigned = Math.random() === 4; } catch (e) { reassigned = e.name; }
const env = [typeof WeakRef, typeof FinalizationRegistry, typeof performance, typeof setTimeout, typeof Intl];
const [a, b] = await Promise.all([host("a", t0, r[0]), host("b", iso, r[1])]);
const t1 = Date.now();
const c = await host("c", t1, Math.random(), a, b);
return { t0, iso, tz, local, r, reassigned, env, t1, c };
"#;

fn determinism_run(seed: u64) -> (Vec<HostCall>, Value) {
    let (mut run, progress) = start(
        &image(Limits::default()),
        seed,
        DETERMINISM,
        Recorder::default().host(),
    );
    let mut calls = progress.calls;
    run.advance_clock(SECOND);
    calls.extend(run.settle(CallId(1), Ok(r#""B""#)).expect("settle b").calls);
    run.advance_clock(SECOND);
    calls.extend(run.settle(CallId(0), Ok(r#""A""#)).expect("settle a").calls);
    run.advance_clock(SECOND);
    let last = run.settle(CallId(2), Ok(r#""C""#)).expect("settle c");
    (calls, fulfilled(&last.state))
}

#[test]
fn same_seed_and_results_give_the_same_calls() {
    let first = determinism_run(SEED);
    assert_eq!(names(&first.0), ["a", "b", "c"]);
    assert_eq!(determinism_run(SEED), first);
}

#[test]
fn another_seed_changes_the_random_values() {
    let (calls, output) = determinism_run(SEED);
    let (other_calls, other_output) = determinism_run(OTHER_SEED);
    assert_ne!(calls, other_calls);
    assert_ne!(output["r"], other_output["r"]);
}

#[test]
fn date_comes_from_the_virtual_clock_in_utc() {
    let (_, output) = determinism_run(SEED);
    assert_eq!(output["t0"], json!(START_UNIX_MS));
    assert_eq!(output["iso"], json!(START_ISO));
    assert_eq!(output["tz"], json!(0));
    assert!(
        output["local"]
            .as_str()
            .is_some_and(|local| local.contains("GMT+0000"))
    );
    assert_eq!(
        output["t1"],
        json!(START_UNIX_MS + 2 * SECOND.as_millis() as u64)
    );
}

#[test]
fn nondeterministic_globals_are_absent_and_math_random_is_frozen() {
    let (_, output) = determinism_run(SEED);
    assert_eq!(
        output["env"],
        json!([ABSENT, ABSENT, ABSENT, ABSENT, ABSENT])
    );
    assert_eq!(output["reassigned"], json!("TypeError"));
}

#[test_case("return;", State::Fulfilled(None) ; "undefined_result")]
#[test_case("return [1, 'two'];", State::Fulfilled(Some(r#"[1,"two"]"#.to_owned())) ; "json_result")]
fn results_are_json(source: &str, expected: State) {
    let (_, progress) = start(
        &image(Limits::default()),
        SEED,
        source,
        Recorder::default().host(),
    );
    assert_eq!(progress.state, expected);
}

#[test_case("return (;", "SyntaxError" ; "syntax_error")]
#[test_case("throw new TypeError('bad');", "TypeError: bad" ; "thrown_error")]
fn script_errors_reject(source: &str, expected_prefix: &str) {
    let (_, progress) = start(
        &image(Limits::default()),
        SEED,
        source,
        Recorder::default().host(),
    );
    let State::Rejected(message) = progress.state else {
        panic!("expected a rejection, got {:?}", progress.state);
    };
    assert!(message.starts_with(expected_prefix), "{message}");
}

#[test]
fn settling_an_unknown_call_is_refused() {
    let (mut run, _) = start(
        &image(Limits::default()),
        SEED,
        PROMISES,
        Recorder::default().host(),
    );
    run.settle(CallId(0), Ok("null")).expect("settle once");
    assert!(matches!(
        run.settle(CallId(0), Ok("null")),
        Err(Error::UnknownCall(0))
    ));
    assert!(matches!(
        run.settle(CallId(9), Ok("null")),
        Err(Error::UnknownCall(9))
    ));
}

#[test]
fn a_run_starts_one_script() {
    let (mut run, _) = start(
        &image(Limits::default()),
        SEED,
        "return 1;",
        Recorder::default().host(),
    );
    assert!(matches!(run.start("return 2;"), Err(Error::AlreadyStarted)));
}

#[test]
fn fingerprint_covers_prelude_and_limits() {
    let base = image(Limits::default()).fingerprint().digest();
    let other_limits = image(Limits {
        polls: LOOP_POLL_BUDGET,
        ..Limits::default()
    });
    let other_prelude = Image::prepare(&RUNTIME, &format!("{PRELUDE};\n"), Limits::default())
        .expect("prepare the edited prelude");
    assert_ne!(other_limits.fingerprint().digest(), base);
    assert_ne!(other_prelude.fingerprint().digest(), base);
}

#[test]
fn a_prelude_that_is_not_a_decoder_is_refused() {
    assert!(matches!(
        Image::prepare(&RUNTIME, "42", Limits::default()),
        Err(Error::Prelude(_))
    ));
}

#[test]
fn the_shared_runtime_compiles_once() {
    warm();
    let first = smol::block_on(Runtime::shared()).expect("shared runtime");
    let second = smol::block_on(Runtime::shared()).expect("shared runtime");
    assert!(first.same(&second));
}

#[test_case(MAX_WASM_STACK_BYTES ; "runtime")]
#[test_case(WASM_STACK_BYTES ; "checker")]
fn the_embedded_artifact_loads_without_compiling(max_wasm_stack: usize) {
    let engine = engine(max_wasm_stack).expect("engine");
    let (_, origin) =
        guest_module(&engine, GUEST_WASM, &PRECOMPILED_GUEST).expect("load the guest");
    assert_eq!(origin, Origin::Embedded);
}

#[test_case(Vec::new() ; "empty")]
#[test_case(fuelled_artifact() ; "another_engine_configuration")]
fn a_refused_artifact_falls_back_to_compiling_the_guest(artifact: Vec<u8>) {
    let engine = engine(MAX_WASM_STACK_BYTES).expect("engine");
    let (module, origin) =
        guest_module(&engine, GUEST_WASM, &artifact_of(artifact)).expect("compile the guest");
    assert_eq!(origin, Origin::Fallback);
    let runtime = Runtime::assemble(engine, module).expect("assemble the runtime");
    let image = Image::prepare(&runtime, PRELUDE, Limits::default()).expect("prepare the prelude");
    let (_, progress) = start(&image, SEED, "return 1 + 1;", Recorder::default().host());
    assert_eq!(fulfilled(&progress.state), json!(2));
}

/// Without a copy-on-write memory image, as on macOS and Windows, instantiating runs guest code
/// that initializes memory, so the run's deadline must already hold.
#[test]
fn a_guest_runs_where_instantiation_initializes_its_memory() {
    let mut config = Config::new();
    compilation::configure(&mut config).memory_init_cow(false);
    let engine = Engine::new(&config).expect("engine");
    let module = Module::new(&engine, GUEST_WASM).expect("compile the guest");
    let runtime = Runtime::assemble(engine, module).expect("assemble the runtime");
    let image = Image::prepare(&runtime, PRELUDE, Limits::default()).expect("prepare the prelude");
    let (_, progress) = start(&image, SEED, "return 1 + 1;", Recorder::default().host());
    assert_eq!(fulfilled(&progress.state), json!(2));
}

/// `bytes` with the digest a build script would write beside them, so the engine sees them.
fn artifact_of(bytes: Vec<u8>) -> Artifact {
    let digest = Box::leak(Box::new(digest(&bytes)));
    Artifact::embedded(bytes.leak(), digest, Encoding::Raw)
}

/// A module wasmtime precompiled with fuel metering, which the runtime's engines leave off.
fn fuelled_artifact() -> Vec<u8> {
    let mut config = Config::new();
    config.consume_fuel(true);
    Engine::new(&config)
        .and_then(|engine| engine.precompile_module(WASM_HEADER))
        .expect("precompile an empty module")
}

#[test]
fn runs_move_across_threads() {
    fn assert_send<T: Send>() {}
    assert_send::<Run>();
    assert_send::<Image>();
    assert_send::<Runtime>();
}

#[test]
fn the_embedded_guest_has_only_the_stack_pointer_mutable() {
    assert!(check_globals(GUEST_WASM).is_ok());
}

fn module_with_globals(mutable: &[bool]) -> Vec<u8> {
    let mut section = vec![mutable.len() as u8];
    for &flag in mutable {
        section.extend([I32, u8::from(flag)]);
        section.extend(I32_ZERO_INIT);
    }
    let mut module = WASM_HEADER.to_vec();
    module.extend([GLOBAL_SECTION, section.len() as u8]);
    module.extend(section);
    module
}

#[test_case(&[true], true ; "stack_pointer_only")]
#[test_case(&[true, false], true ; "stack_pointer_and_constant")]
#[test_case(&[], false ; "no_mutable_global")]
#[test_case(&[true, true], false ; "two_mutable_globals")]
#[test_case(&[false, true], false ; "mutable_global_not_first")]
fn snapshots_require_a_single_mutable_stack_pointer(mutable: &[bool], accepted: bool) {
    assert_eq!(
        check_globals(&module_with_globals(mutable)).is_ok(),
        accepted
    );
}

const FIB: &str = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } return fib(25);";
const MANY_CALLS: &str = r#"
let sum = 0;
for (let i = 0; i < 10; i++) {
  const xs = await Promise.all(Array.from({ length: 100 }, () => host("value")));
  for (const x of xs) sum += x.value;
}
return sum;
"#;

#[test]
#[ignore = "timing smoke; run with --ignored --nocapture"]
fn timing_smoke() {
    let compiling = Instant::now();
    drop(Runtime::new().expect("compile the JavaScript guest"));
    let compile = compiling.elapsed();
    let image = image(Limits {
        host_calls: TIMING_HOST_CALLS,
        ..Limits::default()
    });
    let started = Instant::now();
    let (_, progress) = start(&image, SEED, FIB, Recorder::default().host());
    let fib = started.elapsed();
    assert_eq!(progress.state, State::Fulfilled(Some("75025".to_owned())));

    let started = Instant::now();
    let (mut run, mut progress) = start(&image, SEED, MANY_CALLS, Recorder::default().host());
    while let State::Pending = progress.state {
        let mut next = Vec::new();
        for call in progress.calls {
            next.extend(
                run.settle(call.id, Ok(r#"{"value":7}"#))
                    .expect("settle")
                    .calls,
            );
        }
        progress.calls = next;
        if progress.calls.is_empty() {
            break;
        }
    }
    let calls = started.elapsed();
    let restore = Instant::now();
    drop(image.instantiate(options(SEED), Recorder::default().host()));
    println!(
        "compile {compile:?}; fib25 {fib:?}; {TIMING_HOST_CALLS} host calls {calls:?}; restore {:?}",
        restore.elapsed()
    );
}
