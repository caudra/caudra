//! Runs snippets on the real guest and type checker, against a fake host or the real gateway.

mod crash_points;

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use async_io::Timer;
use caudra_config::decisions::FeatureMode;
use caudra_config::{Effect, PermissionRule, PermissionsConfig, ToolKey};
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::script_runs::{ScriptRunStatus, ScriptSurface};
use caudra_storage::sessions::SessionDatabase;
use futures_lite::future;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use workcell_js_runtime::{
    Checker, Ending, Entry, JournalSink, MAX_SAFE_INTEGER, Settlement, StartRecord,
};

use super::capture::STREAM_CAPTURE_BYTES;
use super::host::{GONE, UNSTARTED};
use super::*;
use crate::code::gateway;
use crate::code::names::HELP;
use crate::code::output::{
    CodeOutcome, SUGGESTIONS_LABEL, UNOBSERVED_LABEL, Unobserved, UnobservedRejection,
    printed_cut_notice,
};
use crate::code::resume::{self, CodeResume, interrupted_runs, owed_reports, plan};
use crate::code::runner::{ReplLease, ReplSlot, SharedRepl, install};
use crate::mcp::stub_session_replying;
use crate::peers::screening_testing::{FLAGGED, screening};
use crate::permissions::{PERMISSION_DENIED_PREFIX, PermissionManager, PermissionMode};
use crate::restart::{DanglingCall, RestoredWork, RunDeadline};
use crate::tools::native::code::CODE_FIELD;
use crate::tools::test_support::{stub_ctx, stub_ctx_with_permissions};
use crate::tools::{CODE_TOOL_NAME, ToolContext};
use crate::{AgentMode, SessionMailbox, StoredSession};

const NAMESPACE: &str = "stub";
const ECHO: &str = "echo";
const REFUSE: &str = "refuse";
const BIG: &str = "big";
const GATE: &str = "gate";
const FIRST: &str = "first";
const SECOND: &str = "second";
const READ: &str = "read";
const WRITE: &str = "write";
const REACH: &str = "reach";
/// A read-first call: refused with its reference until the agent read it.
const GUARDED: &str = "guarded";
/// The reference the fake host marks read when it refuses [`GUARDED`].
const GUARDED_MARK: &str = "stub.guarded";
const GUARDED_UNREAD: &str = "read help(\"stub.guarded\") before calling it";
/// The reference every [`FakeHost`] says the agent had read when a run started.
const RECORDED_READ: &str = "stub.recorded";
/// What `help()` marks read on the fake host.
const HELP_MARK: &str = "stub.write";
const REFUSED: &str = "the user said no";
const PERMISSION_ERROR: &str = "PermissionError";
const REFERENCE_ERROR: &str = "ReferenceError";
const EXTRA: &str = "extra";
const FIRST_SERVER: &str = "first-server";
const OTHER_SERVER: &str = "other-server";
const HELP_TEXT: &str = "stub: echo, refuse, big, gate, first, second, read, write";
const BIG_INTEGER: u64 = 1 << 60;
const GATED_CALLS: usize = 20;
const MODEL: &str = "test/model";
const CWD: &str = "/project";
const LOADING_CHECKER: &str = "loading checker";
const TYPE_CHECKING: &str = "type-checking";
const STRIPPING_TYPES: &str = "stripping types";
const INITIALIZING_RUNTIME: &str = "initializing runtime";
const DEADLINE: Duration = Duration::from_secs(120);
const WITHHELD: &str = "Caudra withheld this code result from you.";
const CRASHED_CALL: &str = "crashed";
const WRITE_IN_FLIGHT: &str = "const a = await stub.echo(1);\ntry { return [a, await stub.write()]; } catch (error) { return [a, (error as HostError).code, (error as HostError).message]; }";
const OTHER_SNIPPET: &str = "return 2;";
const SHOWED_NOTHING: &str = "await stub.echo(1);\nreturn await stub.read();";
const HELP_FIRST: &str = "await help(\"stub\");\nawait stub.echo(1);\nreturn await stub.read();";
const SOURCE_CHANGED: &str = "the script changed since this run started";
const UNAWAITED_CALL: &str = "unawaited";
const BUSY_CALL: &str = "busy";
const FIRST_CALL: CallId = CallId(0);
const BOUND_FIRST: &str = "first";
const BOUND_SECOND: &str = "second";
const NO_ARGUMENTS: &str = r#"{"args":[]}"#;
const BUSY_LOOP: &str = "while (true) {}";
const NOT_STOPPED: &str = "the cancelled run did not stop";
const RECORDED_TIMEOUT: Duration = Duration::from_secs(60);
const DEADLINE_LEFT: Duration = Duration::from_secs(2);
const UNAWAITED_ARGUMENT: &str =
    "argument `scope` of stub.echo() is a Promise; did you forget await?";
const UNAWAITED_RESULT: &str = "`p` in the result is a Promise; did you forget await?";
const STORED_FUNCTION: &str = "the value of store(\"k\") is a function, which cannot cross as JSON";
const TIMED_OUT: &str = "the call ran past its timeout";
const SECONDS_REFUSED: &str = "withTimeout() takes a number of seconds greater than 0";
const NONE_TIMED: &str = "withTimeout() times only the calls its function starts before its first await, and this one started none";
const OUTER_TIMEOUT: Duration = Duration::from_secs(2);
const INNER_TIMEOUT: Duration = Duration::from_millis(500);
const DECLARATIONS: &str = r#"declare function help(topic?: string | null): Promise<string>;
declare function store(key: string, value: unknown): void;
declare function load<T = any>(key: string): T | undefined;
declare function withTimeout<T>(seconds: number, start: () => Promise<T>): Promise<T>;
declare const console: { log(...values: unknown[]): void; warn(...values: unknown[]): void };
interface HostError extends Error { code?: string; suggestions?: readonly string[] }
declare const stub: {
  echo<T>(value: T): Promise<T>;
  refuse(): Promise<void>;
  big(): Promise<string>;
  gate(): Promise<null>;
  first(): Promise<string>;
  second(): Promise<string>;
  read(): Promise<string>;
  write(): Promise<string>;
  reach(namespace: string): Promise<string>;
  guarded(): Promise<string>;
};
"#;

/// Answers `stub` calls: `read` and `write` never settle when `hanging`, and only `read` is safe to
/// make again. A call with a timeout rejects with code `timeout` once it passes.
struct FakeHost {
    hanging: bool,
    namespaces: Vec<String>,
    dispatched: Mutex<Vec<String>>,
    timeouts: Mutex<Vec<Option<Duration>>>,
    statuses: Mutex<Vec<String>>,
    status: flume::Sender<String>,
    started: flume::Sender<String>,
    gate: flume::Receiver<()>,
    handoff: (flume::Sender<()>, flume::Receiver<()>),
    in_flight: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    /// The server every namespace is bound to, when they are bound at all.
    server: Option<&'static str>,
    /// What a resume marked read again.
    restored: Mutex<Vec<String>>,
    /// What `help()` marked read.
    marked: Mutex<Vec<String>>,
}

/// What a test sees of a [`FakeHost`]: the run's status as it changes, which calls started, and
/// the gate that holds `gate()`.
struct Controls {
    status: flume::Receiver<String>,
    started: flume::Receiver<String>,
    gate: flume::Sender<()>,
}

impl FakeHost {
    fn new(hanging: bool) -> (Arc<Self>, Controls) {
        Self::serving(hanging, &[NAMESPACE])
    }

    /// A host whose `namespaces` all answer as `stub` does.
    fn serving(hanging: bool, namespaces: &[&str]) -> (Arc<Self>, Controls) {
        Self::bound(hanging, namespaces, None)
    }

    /// [`Self::serving`], with every namespace bound to `server` when given.
    fn bound(
        hanging: bool,
        namespaces: &[&str],
        server: Option<&'static str>,
    ) -> (Arc<Self>, Controls) {
        let (status, status_rx) = flume::unbounded();
        let (started, started_rx) = flume::unbounded();
        let (gate_tx, gate) = flume::unbounded();
        let host = Arc::new(Self {
            hanging,
            namespaces: namespaces
                .iter()
                .map(|&namespace| namespace.to_owned())
                .collect(),
            dispatched: Mutex::default(),
            timeouts: Mutex::default(),
            statuses: Mutex::default(),
            status,
            started,
            gate,
            handoff: flume::unbounded(),
            in_flight: Arc::default(),
            most: Arc::default(),
            server,
            restored: Mutex::default(),
            marked: Mutex::default(),
        });
        let controls = Controls {
            status: status_rx,
            started: started_rx,
            gate: gate_tx,
        };
        (host, controls)
    }

    fn dispatched(&self) -> Vec<String> {
        self.dispatched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The timeout each call that reached the host carried, in the order they did.
    fn timeouts(&self) -> Vec<Option<Duration>> {
        self.timeouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn statuses(&self) -> Vec<String> {
        std::mem::take(&mut *self.statuses.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn restored(&self) -> Vec<String> {
        self.restored
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether the agent read `reference` in this process or a resume marked it read again.
    fn has_read(&self, reference: &str) -> bool {
        ScriptHost::read(self)
            .into_iter()
            .chain(self.restored())
            .any(|read| read == reference)
    }
}

impl ScriptHost for FakeHost {
    fn call(&self, call: ScriptCall) -> ScriptInvocation {
        let qualified = match &call.namespace {
            Some(namespace) => format!("{namespace}.{}", call.name),
            None => call.name.clone(),
        };
        self.dispatched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(qualified);
        self.timeouts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call.timeout);
        if call.namespace.is_none() && call.name == HELP {
            self.marked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(HELP_MARK.to_owned());
            return ScriptInvocation::Ready(Ok(json!(HELP_TEXT)));
        }
        if call.name == GUARDED && !self.has_read(GUARDED_MARK) {
            self.marked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(GUARDED_MARK.to_owned());
            return ScriptInvocation::Ready(Err(ScriptError::new(
                ScriptErrorKind::Runtime,
                GUARDED_UNREAD,
            )
            .with_code(ErrorCode::ReadFirst)));
        }
        let timeout = call.timeout;
        let name = call.name;
        let argument = call.args.into_iter().next().unwrap_or(Value::Null);
        let hanging = self.hanging;
        let started = self.started.clone();
        let gate = self.gate.clone();
        let (handoff_tx, handoff_rx) = self.handoff.clone();
        let in_flight = self.in_flight.clone();
        let most = self.most.clone();
        let answer = async move {
            if name == GATE {
                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
            }
            let _ = started.send(name.clone());
            match name.as_str() {
                ECHO | REACH => Ok(argument),
                REFUSE => Err(ScriptError::new(ScriptErrorKind::Permission, REFUSED)
                    .with_code(ErrorCode::Denied)),
                BIG => Ok(json!(BIG_INTEGER)),
                GATE => {
                    let _ = gate.recv_async().await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Ok(Value::Null)
                }
                FIRST => {
                    let _ = handoff_rx.recv_async().await;
                    Ok(json!(FIRST))
                }
                SECOND => {
                    let _ = handoff_tx.send(());
                    Ok(json!(SECOND))
                }
                READ | WRITE if hanging => future::pending().await,
                READ | WRITE | GUARDED => Ok(json!(name)),
                _ => Err(ScriptError::new(
                    ScriptErrorKind::Attribute,
                    format!("{NAMESPACE} has no member {name}"),
                )
                .with_code(ErrorCode::NotFound)
                .with_suggestions([ECHO])),
            }
        };
        ScriptInvocation::Deferred(Box::pin(async move {
            let Some(timeout) = timeout else {
                return answer.await;
            };
            future::or(answer, async move {
                Timer::after(timeout).await;
                Err(ScriptError::new(ScriptErrorKind::Runtime, TIMED_OUT)
                    .with_code(ErrorCode::Timeout))
            })
            .await
        }))
    }

    fn declarations(&self) -> String {
        DECLARATIONS.to_owned()
    }

    fn namespaces(&self) -> Vec<String> {
        self.namespaces.clone()
    }

    fn bindings(&self) -> BTreeMap<String, Value> {
        self.server
            .map(|server| {
                self.namespaces
                    .iter()
                    .map(|namespace| (namespace.clone(), json!(server)))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn read(&self) -> Vec<String> {
        let marked = self.marked.lock().unwrap_or_else(PoisonError::into_inner);
        [RECORDED_READ.to_owned()]
            .into_iter()
            .chain(marked.iter().cloned())
            .collect()
    }

    fn resuming(&self, read: Vec<String>) {
        *self.restored.lock().unwrap_or_else(PoisonError::into_inner) = read;
    }

    /// `reach(namespace)` reaches the namespace it names.
    fn reached(&self, call: &ScriptCall, _started: &BTreeMap<String, Value>) -> Option<String> {
        (call.name == REACH)
            .then(|| call.args.first()?.as_str().map(str::to_owned))
            .flatten()
    }

    fn replay_safe(&self, call: &ScriptCall) -> bool {
        [READ, GUARDED].contains(&call.name.as_str())
    }

    fn status(&self, status: &str) {
        let _ = self.status.send(status.to_owned());
        self.statuses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(status.to_owned());
    }
}

/// A saved session to keep runs in.
struct Stored {
    _temp: TempDir,
    state_dir: StateDir,
    session: SessionId,
}

impl Stored {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(MODEL, CWD);
        session.save(&state_dir).unwrap();
        Self {
            _temp: temp,
            state_dir,
            session: session.id,
        }
    }

    /// The record of call `call` in a conversation of `conversation`, in order.
    fn record(&self, call: &str, conversation: &[&str]) -> RunRecord {
        RunRecord {
            state_dir: self.state_dir.clone(),
            session_id: self.session,
            tool_use_id: call.to_owned(),
            conversation: conversation.iter().map(|call| (*call).to_owned()).collect(),
        }
    }

    fn running(&self) -> String {
        let database = SessionDatabase::open(&self.state_dir).unwrap();
        let [run] = database
            .running_script_runs(self.session)
            .unwrap()
            .try_into()
            .unwrap();
        run.run_id
    }
}

struct Options {
    record: Option<RunRecord>,
    reset: bool,
    timeout: Option<Duration>,
    cancel: CancelToken,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            record: None,
            reset: false,
            timeout: None,
            cancel: CancelToken::none(),
        }
    }
}

async fn start(
    runner: &JsRunner,
    code: &str,
    host: &Arc<FakeHost>,
    slot: &SharedRepl,
    options: Options,
) -> ScriptOutcome {
    runner
        .run(ScriptRun {
            code: code.to_owned(),
            host: host.clone(),
            state: ReplLease::acquire(slot).await,
            cancel: options.cancel,
            reset: options.reset,
            timeout: options.timeout,
            record: options.record,
        })
        .await
}

fn run_with(code: &str, host: &Arc<FakeHost>, options: Options) -> Option<ScriptOutput> {
    let slot = ReplSlot::shared(false);
    smol::block_on(start(&JsRunner::default(), code, host, &slot, options)).output
}

fn run(code: &str) -> ScriptOutput {
    let (host, _controls) = FakeHost::new(false);
    run_with(code, &host, Options::default()).expect("the run was not cancelled")
}

fn completed(code: &str) -> Value {
    let output = run(code);
    assert_eq!(output.status, ScriptStatus::Completed, "{output:?}");
    output.result
}

/// Runs `code` until the fake host starts `hang`, then drops the run as a crash would.
fn crash(code: &str, stored: &Stored, hang: &str) -> String {
    let options = Options {
        record: Some(stored.record(CRASHED_CALL, &[CRASHED_CALL])),
        ..Options::default()
    };
    crash_with(code, stored, hang, options)
}

fn crash_with(code: &str, stored: &Stored, hang: &str, options: Options) -> String {
    crash_serving(code, stored, hang, options, FakeHost::new(true))
}

fn crash_serving(
    code: &str,
    stored: &Stored,
    hang: &str,
    options: Options,
    (host, controls): (Arc<FakeHost>, Controls),
) -> String {
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let crashed = smol::block_on(future::or(
        async { Some(start(&runner, code, &host, &slot, options).await) },
        async {
            while controls.started.recv_async().await.unwrap() != hang {}
            None
        },
    ));
    assert!(crashed.is_none(), "{crashed:?}");
    stored.running()
}

fn resume(code: &str, stored: &Stored, run_id: String) -> (ScriptOutput, Vec<String>) {
    resume_serving(code, stored, run_id, FakeHost::new(false).0)
}

fn resume_serving(
    code: &str,
    stored: &Stored,
    run_id: String,
    host: Arc<FakeHost>,
) -> (ScriptOutput, Vec<String>) {
    let outcome = smol::block_on(JsRunner::default().resume(ScriptResume {
        state_dir: stored.state_dir.clone(),
        run_id,
        code: code.to_owned(),
        host: host.clone(),
        cancel: CancelToken::none(),
    }));
    (outcome.output.expect("not cancelled"), host.dispatched())
}

#[test]
fn calls_start_when_made_even_unawaited() {
    let (host, _controls) = FakeHost::new(false);
    let output = run_with(
        "stub.echo(1); stub.echo(2); return 0;",
        &host,
        Options::default(),
    )
    .unwrap();
    assert_eq!(output.result, json!(0));
    assert_eq!(host.dispatched(), ["stub.echo", "stub.echo"]);
}

/// More unawaited calls than run at once, `gate()` first: the snippet returns before any of them
/// settles, and its run stays open until every one has run and settled in the journal.
#[test]
fn unawaited_calls_all_run_and_settle_before_the_run_ends() {
    let stored = Stored::new();
    let (host, controls) = FakeHost::new(false);
    let code =
        format!("stub.gate();\nfor (let i = 0; i < {GATED_CALLS}; i++) stub.echo(i);\nreturn 0;");
    let options = Options {
        record: Some(stored.record(UNAWAITED_CALL, &[UNAWAITED_CALL])),
        ..Options::default()
    };
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let (outcome, run_id) = smol::block_on(future::zip(
        start(&runner, &code, &host, &slot, options),
        async {
            while controls.started.recv_async().await.unwrap() != GATE {}
            let run_id = stored.running();
            controls.gate.send(()).unwrap();
            run_id
        },
    ));
    assert_eq!(outcome.output.unwrap().result, json!(0));
    assert_eq!(host.dispatched().len(), GATED_CALLS + 1);
    let database = SessionDatabase::open(&stored.state_dir).unwrap();
    let calls = database.load_script_calls(&run_id).unwrap();
    assert_eq!(calls.len(), GATED_CALLS + 1);
    assert!(
        calls.iter().all(|call| call.settlement.is_some()),
        "{calls:?}"
    );
    assert_eq!(
        database.load_script_run(&run_id).unwrap().unwrap().status,
        ScriptRunStatus::Fulfilled
    );
}

/// `second` settles before `first`, which waits for it.
#[test]
fn promise_all_keeps_the_order_the_calls_were_made_in() {
    assert_eq!(
        completed("return await Promise.all([stub.first(), stub.second()]);"),
        json!([FIRST, SECOND])
    );
}

#[test]
fn a_refused_call_rejects_where_it_was_awaited_and_can_be_caught() {
    assert_eq!(
        completed(
            "try { await stub.refuse(); return null; } catch (error) { return [(error as Error).name, (error as Error).message]; }"
        ),
        json!(["PermissionError", REFUSED])
    );
}

#[test]
fn a_failed_call_throws_its_code_and_suggestions() {
    assert_eq!(
        completed(
            "try { await (stub as any).ecko(1); return null; } catch (error) { const e = error as HostError; return [e.name, e.code, e.suggestions, Object.isFrozen(e.suggestions)]; }"
        ),
        json!(["TypeError", ErrorCode::NotFound.as_str(), [ECHO], true])
    );
}

/// Uncaught, the error's code and suggestions reach the run's outcome and what the model reads.
#[test]
fn an_uncaught_host_error_reports_its_code_and_suggestions() {
    const MISSPELT: &str = "ecko";
    let ctx = gateway_ctx();
    let code = format!("return await (stub as any).{MISSPELT}({{}});");
    let output = smol::block_on(gateway::run(&ctx, code, false, DEADLINE));
    let CodeOutcome::Raised {
        code, suggestions, ..
    } = &output.outcome
    else {
        panic!("{output:?}");
    };
    assert_eq!(
        (code.as_deref(), suggestions.as_slice()),
        (
            Some(ErrorCode::NotFound.as_str()),
            [ECHO.to_owned()].as_slice()
        )
    );
    let text = output.model_text();
    assert!(
        text.contains(&format!("({})", ErrorCode::NotFound.as_str())),
        "{text}"
    );
    assert!(
        text.contains(&format!("{SUGGESTIONS_LABEL} {ECHO}")),
        "{text}"
    );
}

/// A call the snippet never awaited still settles before the run ends, and its rejection reaches
/// the output beside the result.
#[test]
fn an_unawaited_rejection_is_reported_beside_the_result() {
    let output = run("stub.refuse(); return 1;");
    assert_eq!(output.result, json!(1));
    assert_eq!(
        output.unobserved,
        Unobserved {
            rejections: vec![UnobservedRejection {
                name: PERMISSION_ERROR.to_owned(),
                message: REFUSED.to_owned(),
                code: Some(ErrorCode::Denied.as_str().to_owned()),
            }],
            more: 0,
        }
    );
}

/// Through the real gateway, the model reads the rejection nothing awaited after the result.
#[test]
fn the_model_reads_an_unawaited_rejection_with_its_code() {
    let ctx = gateway_ctx();
    let code = "(stub as any).ecko(1); return 1;".to_owned();
    let output = smol::block_on(gateway::run(&ctx, code, false, DEADLINE));
    assert_eq!(output.outcome, CodeOutcome::Completed);
    let text = output.model_text();
    let listed = format!(
        "{UNOBSERVED_LABEL}\n- TypeError ({}):",
        ErrorCode::NotFound.as_str()
    );
    assert!(text.contains(&listed), "{text}");
}

/// Through the real gateway, printing past the cap on either stream marks the output cut, and
/// the model reads so after what was kept.
#[test_case("log", STREAM_CAPTURE_BYTES, true ; "stdout_past_the_cap")]
#[test_case("warn", STREAM_CAPTURE_BYTES, true ; "stderr_past_the_cap")]
#[test_case("log", 1, false ; "within_the_cap")]
fn printing_past_the_cap_tells_the_model_it_was_cut(stream: &str, bytes: usize, cut: bool) {
    let ctx = gateway_ctx();
    let code = format!("console.{stream}(\"x\".repeat({bytes})); return 1;");
    let output = smol::block_on(gateway::run(&ctx, code, false, DEADLINE));
    assert_eq!(output.printed_truncated, cut);
    let text = output.model_text();
    assert_eq!(text.contains(&printed_cut_notice()), cut, "{text}");
}

#[test_case("return [(stub as any).nope === undefined, await (stub as any).nope().catch((error: Error) => error.message)];", json!([false, "stub has no member nope"]) ; "an_unknown_member_rejects_with_the_hosts_reason")]
#[test_case("try { return (globalThis as any).nothere; } catch (error) { return [(error as Error).name, (error as Error).message]; }", json!(["ReferenceError", "nothere is not defined; the host namespaces are stub, beside help, withTimeout, store, load and console"]) ; "an_unknown_global_names_the_namespaces")]
#[test_case("return await help();", json!(HELP_TEXT) ; "help_is_an_async_call")]
fn names_resolve_to_what_the_host_offers(code: &str, expected: Value) {
    assert_eq!(completed(code), expected);
}

#[test_case("return [NaN, Infinity, -Infinity, undefined, -0];", json!([null, null, null, null, 0]) ; "non_json_numbers_become_null")]
#[test_case("return undefined;", Value::Null ; "undefined_is_no_result")]
#[test_case("return await stub.big();", json!(BIG_INTEGER.to_string()) ; "an_unsafe_integer_arrives_as_a_string")]
#[test_case("return await stub.echo(9007199254740991);", json!(MAX_SAFE_INTEGER) ; "a_safe_integer_stays_a_number")]
#[test_case("return await stub.echo({ a: undefined, b: [undefined] });", json!({"b": [null]}) ; "undefined_members_drop_and_elements_become_null")]
#[test_case("try { await stub.echo(1n); return null; } catch (error) { return (error as Error).name; }", json!("TypeError") ; "a_bigint_argument_is_a_type_error")]
fn only_json_crosses(code: &str, expected: Value) {
    assert_eq!(completed(code), expected);
}

#[test_case("return 1n;", "BigInt" ; "a_bigint_result")]
#[test_case("const a: { self?: unknown } = {}; a.self = a; return a;", "circular" ; "a_cyclic_result")]
fn a_result_that_is_not_json_is_a_clear_error(code: &str, expected: &str) {
    let output = run(code);
    let exception = output.exception.expect("the result was refused");
    assert_eq!(output.status, ScriptStatus::Exception);
    assert!(exception.message.contains(expected), "{exception:?}");
}

/// A Promise or a function would cross as `{}` or not at all, so a call or `store()` refuses it.
#[test_case("try { await stub.echo({ scope: stub.echo(1) }); return null; } catch (error) { return [(error as Error).name, (error as Error).message]; }", UNAWAITED_ARGUMENT ; "an_unawaited_argument")]
#[test_case("try { store(\"k\", () => 1); return null; } catch (error) { return [(error as Error).name, (error as Error).message]; }", STORED_FUNCTION ; "a_stored_function")]
fn what_json_would_lose_is_refused_where_it_crosses(code: &str, expected: &str) {
    assert_eq!(completed(code), json!([TYPE_ERROR, expected]));
}

#[test]
fn a_result_holding_a_promise_fails_the_run() {
    let output = run("return { p: stub.echo(1) };");
    let exception = output.exception.expect("the result was refused");
    assert_eq!(output.status, ScriptStatus::Exception);
    assert_eq!(exception.kind, TYPE_ERROR);
    assert!(
        exception.message.starts_with(UNAWAITED_RESULT),
        "{exception:?}"
    );
}

/// The snippet already ran, so a function in its result is dropped as `JSON.stringify` drops it.
#[test]
fn a_function_in_the_result_is_dropped() {
    assert_eq!(completed("return { f: () => 1, a: 1 };"), json!({ "a": 1 }));
}

#[test]
fn a_type_error_is_refused_with_its_code_and_position() {
    let output = run("const count: number = \"three\";\nreturn count;");
    assert_eq!(output.status, ScriptStatus::Rejected);
    let exception = output.exception.unwrap();
    assert_eq!(exception.kind, TYPE_ERROR);
    assert!(
        exception.message.starts_with("1:7: TS2322:"),
        "{}",
        exception.message
    );
}

#[test]
fn a_run_reports_what_it_is_doing_loading_the_checker_only_once() {
    let checker: &'static Checker = Box::leak(Box::new(Checker::new().unwrap()));
    let runner = JsRunner::with_checker(checker);
    let (host, _controls) = FakeHost::new(false);
    let slot = ReplSlot::shared(false);
    let code = "return await stub.echo(1);";
    smol::block_on(start(&runner, code, &host, &slot, Options::default()));
    let cold = host.statuses();
    smol::block_on(start(&runner, code, &host, &slot, Options::default()));
    let warm = host.statuses();
    let waiting = "waiting on 1 call";
    assert_eq!(
        cold,
        [
            INITIALIZING_RUNTIME,
            LOADING_CHECKER,
            TYPE_CHECKING,
            STRIPPING_TYPES,
            RUNNING,
            waiting,
            RUNNING,
            ""
        ]
    );
    assert_eq!(
        warm,
        [
            TYPE_CHECKING,
            STRIPPING_TYPES,
            RUNNING,
            waiting,
            RUNNING,
            ""
        ]
    );
}

#[test]
fn no_more_calls_run_at_once_than_the_cap() {
    let (host, controls) = FakeHost::new(false);
    let code = format!(
        "return (await Promise.all(Array.from({{ length: {GATED_CALLS} }}, () => stub.gate()))).length;"
    );
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let (outcome, ()) = smol::block_on(future::zip(
        start(&runner, &code, &host, &slot, Options::default()),
        async {
            for _ in 0..MAX_CONCURRENT_CALLS {
                controls.started.recv_async().await.unwrap();
            }
            for _ in 0..GATED_CALLS {
                controls.gate.send(()).unwrap();
            }
        },
    ));
    assert_eq!(outcome.output.unwrap().result, json!(GATED_CALLS));
    assert_eq!(host.most.load(Ordering::SeqCst), MAX_CONCURRENT_CALLS);
}

#[test]
fn a_call_past_the_cap_rejects_where_it_was_made() {
    let code = format!(
        "let made = 0;\nawait help();\nfor (let i = 0; i <= {MAX_HOST_CALLS}; i++) {{\n  try {{ await stub.echo(i); made++; }} catch (error) {{ return [made, (error as Error).message]; }}\n}}\nreturn made;"
    );
    assert_eq!(completed(&code), json!([MAX_HOST_CALLS, CALL_LIMIT]));
}

/// The budget is the journal's, so a resume does not start a fresh one. `help()` never counts.
#[test]
fn a_resumed_run_keeps_the_budget_it_spent_before_the_crash() {
    let code = format!(
        "await help();\nfor (let i = 1; i < {MAX_HOST_CALLS}; i++) await stub.echo(i);\nawait help();\nconst last = await stub.read();\ntry {{ return await stub.echo(0); }} catch (error) {{ return [last, (error as HostError).code, (error as HostError).message]; }}"
    );
    let expected = completed(&code);
    let stored = Stored::new();
    let run_id = crash(&code, &stored, READ);
    let (output, dispatched) = resume(&code, &stored, run_id);
    assert_eq!(output.result, expected);
    assert_eq!(
        (&output.result[1], &output.result[2]),
        (&json!(ErrorCode::CallLimit.as_str()), &json!(CALL_LIMIT))
    );
    assert_eq!(dispatched, [format!("{NAMESPACE}.{READ}")]);
}

#[test]
fn printed_output_is_kept_up_to_its_cap() {
    let output = run(&format!(
        "console.log(\"x\".repeat({STREAM_CAPTURE_BYTES})); console.warn(\"careful\");"
    ));
    assert!(output.stdout_truncated);
    assert_eq!(output.stdout.len(), STREAM_CAPTURE_BYTES);
    assert_eq!(
        (output.stderr.as_str(), output.stderr_truncated),
        ("careful\n", false)
    );
}

#[test]
fn a_run_past_its_deadline_is_limited_as_timed_out() {
    let (host, _controls) = FakeHost::new(false);
    let options = Options {
        timeout: Some(Duration::ZERO),
        ..Options::default()
    };
    let output = run_with("return 1;", &host, options).unwrap();
    assert_eq!(
        (output.status, output.timed_out),
        (ScriptStatus::Limited, true)
    );
}

/// The guest is stopped mid-loop, past the snippet's own `catch`.
#[test]
fn a_cancelled_run_stops_uncatchably_and_records_its_end() {
    let stored = Stored::new();
    let (host, controls) = FakeHost::new(false);
    let (trigger, cancel) = CancelToken::new();
    let options = Options {
        record: Some(stored.record("cancelled", &["cancelled"])),
        cancel,
        ..Options::default()
    };
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let code = "await stub.echo(1);\ntry { while (true) {} } catch { return \"caught\"; }";
    let (outcome, ()) = smol::block_on(future::zip(
        start(&runner, code, &host, &slot, options),
        async {
            controls.started.recv_async().await.unwrap();
            trigger.cancel();
        },
    ));
    assert!(outcome.output.is_none(), "{:?}", outcome.output);
    let database = SessionDatabase::open(&stored.state_dir).unwrap();
    assert!(
        database
            .running_script_runs(stored.session)
            .unwrap()
            .is_empty()
    );
}

/// A loop before the first call is stopped too, long before the run's compute budget would.
#[test]
fn a_run_cancelled_before_its_first_call_stops_at_once() {
    let stored = Stored::new();
    let (host, controls) = FakeHost::new(false);
    let (trigger, cancel) = CancelToken::new();
    let options = Options {
        record: Some(stored.record(BUSY_CALL, &[BUSY_CALL])),
        cancel,
        ..Options::default()
    };
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let run = future::zip(start(&runner, BUSY_LOOP, &host, &slot, options), async {
        while controls.status.recv_async().await.unwrap() != RUNNING {}
        trigger.cancel();
    });
    let (outcome, ()) = smol::block_on(future::or(run, async {
        Timer::after(DEADLINE).await;
        panic!("{NOT_STOPPED}")
    }));
    assert!(outcome.output.is_none(), "{:?}", outcome.output);
    let database = SessionDatabase::open(&stored.state_dir).unwrap();
    assert!(
        database
            .running_script_runs(stored.session)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn stores_reach_later_runs_of_the_conversation_only() {
    let stored = Stored::new();
    let (host, _controls) = FakeHost::new(false);
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let step = |call: &str, conversation: &[&str], reset: bool, code: &str| {
        let options = Options {
            record: Some(stored.record(call, conversation)),
            reset,
            ..Options::default()
        };
        let outcome = smol::block_on(start(&runner, code, &host, &slot, options));
        outcome.output.unwrap().result
    };
    let read_then_store = |value: u32| {
        format!(
            "const before = load<number>(\"n\") ?? null; store(\"n\", {value}); return [before, load<number>(\"n\") ?? null];"
        )
    };
    assert_eq!(
        step("a", &["a"], false, &read_then_store(1)),
        json!([null, 1])
    );
    assert_eq!(
        step("b", &["a", "b"], false, &read_then_store(2)),
        json!([1, 2])
    );
    assert_eq!(
        step("c", &["a", "b", "c"], false, "return load(\"n\");"),
        json!(2)
    );
    assert_eq!(
        step("d", &["a", "d"], false, "return load(\"n\");"),
        json!(1),
        "a rewind to before b drops what b stored"
    );
    assert_eq!(
        step("e", &["a", "d", "e"], true, "return load(\"n\") ?? null;"),
        Value::Null
    );
    assert_eq!(
        step(
            "f",
            &["a", "d", "e", "f"],
            false,
            "return load(\"n\") ?? null;"
        ),
        Value::Null,
        "a reset run hands on an empty store"
    );
}

/// A value stored once a call's answer may have reached the run makes every run that loads it
/// external, though that run calls nothing. One stored before the first such call does not.
#[test]
fn a_stored_value_remembers_whether_outside_text_may_have_reached_it() {
    let (host, _controls) = FakeHost::new(false);
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let step = |reset: bool, code: &str| {
        let options = Options {
            reset,
            ..Options::default()
        };
        let outcome = smol::block_on(start(&runner, code, &host, &slot, options));
        (outcome.output.unwrap().result, outcome.external)
    };
    assert_eq!(
        step(
            false,
            "store(\"before\", 1); const answer = await stub.echo(2); store(\"after\", answer); return null;"
        ),
        (Value::Null, true)
    );
    assert_eq!(step(false, "return load(\"before\");"), (json!(1), false));
    assert_eq!(step(false, "return load(\"after\");"), (json!(2), true));
    assert_eq!(
        step(true, "return load(\"after\") ?? null;"),
        (Value::Null, false)
    );
}

/// Run `a` stores 1. Run `b`, a crash cut off and nothing resumed, hands on the store it started
/// from to run `c`: `a`'s, or the empty store of a reset.
#[test_case(false, json!(1) ; "the_store_before_it")]
#[test_case(true, Value::Null ; "the_empty_store_of_a_reset")]
fn an_abandoned_run_hands_on_the_store_it_started_from(reset: bool, expected: Value) {
    let stored = Stored::new();
    let (host, _controls) = FakeHost::new(false);
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let step = |call: &str, conversation: &[&str], code: &str| {
        let options = Options {
            record: Some(stored.record(call, conversation)),
            ..Options::default()
        };
        smol::block_on(start(&runner, code, &host, &slot, options))
            .output
            .unwrap()
            .result
    };
    step("a", &["a"], "store(\"n\", 1); return null;");
    let options = Options {
        record: Some(stored.record("b", &["a", "b"])),
        reset,
        ..Options::default()
    };
    let run_id = crash_with(
        "store(\"n\", 2);\nawait stub.write();",
        &stored,
        WRITE,
        options,
    );
    smol::block_on(resume::abandon(stored.state_dir.clone(), vec![run_id]));
    assert_eq!(
        step("c", &["a", "b", "c"], "return load(\"n\") ?? null;"),
        expected
    );
}

#[test]
fn a_run_that_throws_keeps_none_of_its_stores() {
    let (host, _controls) = FakeHost::new(false);
    let slot = ReplSlot::shared(false);
    let runner = JsRunner::default();
    let code = "const n = (load<number>(\"n\") ?? 0) + 1; store(\"n\", n); if (n > 1) throw new Error(\"no\"); return null;";
    for _ in 0..2 {
        smol::block_on(start(&runner, code, &host, &slot, Options::default()));
    }
    let outcome = smol::block_on(start(
        &runner,
        "return load(\"n\");",
        &host,
        &slot,
        Options::default(),
    ));
    assert_eq!(outcome.output.unwrap().result, json!(1));
}

/// A safe call in flight at the crash is made once more; nothing settled is made again.
#[test]
fn a_resumed_run_returns_what_an_uninterrupted_one_does() {
    let code = "const a = await stub.echo(1);\nconst b = await stub.read();\nreturn [a, b];";
    let expected = completed(code);
    let stored = Stored::new();
    let run_id = crash(code, &stored, READ);
    let (output, dispatched) = resume(code, &stored, run_id);
    assert_eq!(output.result, expected);
    assert_eq!(dispatched, [format!("{NAMESPACE}.{READ}")]);
}

#[test]
fn an_unsafe_call_in_flight_at_the_crash_rejects_as_interrupted() {
    let stored = Stored::new();
    let run_id = crash(WRITE_IN_FLIGHT, &stored, WRITE);
    let (output, dispatched) = resume(WRITE_IN_FLIGHT, &stored, run_id);
    assert_eq!(
        output.result,
        json!([1, ErrorCode::Interrupted.as_str(), INTERRUPTED])
    );
    assert!(dispatched.is_empty(), "{dispatched:?}");
}

fn crash_then_resume(
    code: &str,
    crashed: (Arc<FakeHost>, Controls),
    resumed: Arc<FakeHost>,
) -> (Value, Vec<String>) {
    let stored = Stored::new();
    let options = Options {
        record: Some(stored.record(CRASHED_CALL, &[CRASHED_CALL])),
        ..Options::default()
    };
    let run_id = crash_serving(code, &stored, READ, options, crashed);
    let (output, dispatched) = resume_serving(code, &stored, run_id, resumed);
    (output.result, dispatched)
}

/// The run still names the namespace it started with, but a call on it is never made.
#[test]
fn a_namespace_gone_since_the_start_resolves_but_its_calls_are_unavailable() {
    let code = format!(
        "const extra = (globalThis as any).{EXTRA};\nconst read = await stub.read();\ntry {{ return [read, await extra.echo(1)]; }} catch (error) {{ return [read, (error as HostError).code, (error as HostError).message]; }}"
    );
    let (result, dispatched) = crash_then_resume(
        &code,
        FakeHost::serving(true, &[NAMESPACE, EXTRA]),
        FakeHost::serving(false, &[NAMESPACE]).0,
    );
    assert_eq!(
        result,
        json!([
            READ,
            ErrorCode::Unavailable.as_str(),
            format!("`{EXTRA}` {GONE}")
        ])
    );
    assert_eq!(dispatched, [format!("{NAMESPACE}.{READ}")]);
}

/// A namespace bound to another server since the run started still resolves, but a call on it
/// that the resume would make again is never made.
#[test_case(Some(FIRST_SERVER), Some(FIRST_SERVER), true ; "bound_the_same")]
#[test_case(Some(FIRST_SERVER), Some(OTHER_SERVER), false ; "bound_otherwise")]
#[test_case(None, Some(OTHER_SERVER), false ; "unbound_at_the_start")]
#[test_case(None, None, true ; "never_bound")]
fn a_namespace_bound_otherwise_since_the_start_makes_no_call(
    started: Option<&'static str>,
    resumed: Option<&'static str>,
    made: bool,
) {
    let code =
        "try { return await stub.read(); } catch (error) { return (error as HostError).code; }";
    let (result, dispatched) = crash_then_resume(
        code,
        FakeHost::bound(true, &[NAMESPACE], started),
        FakeHost::bound(false, &[NAMESPACE], resumed).0,
    );
    let expected = match made {
        true => (json!(READ), vec![format!("{NAMESPACE}.{READ}")]),
        false => (json!(ErrorCode::Unavailable.as_str()), Vec::new()),
    };
    assert_eq!((result, dispatched), expected);
}

/// A namespace the host defines since a run started stays undefined when that run resumes,
/// while a fresh run sees it.
#[test_case(true, json!(REFERENCE_ERROR) ; "in_the_resumed_run")]
#[test_case(false, json!(false) ; "not_in_a_fresh_run")]
fn a_namespace_added_since_the_start_stays_undefined(resumed: bool, expected: Value) {
    let code = format!(
        "await stub.read();\ntry {{ return (globalThis as any).{EXTRA} === undefined; }} catch (error) {{ return (error as Error).name; }}"
    );
    let (host, _controls) = FakeHost::serving(false, &[NAMESPACE, EXTRA]);
    let result = match resumed {
        true => crash_then_resume(&code, FakeHost::new(true), host).0,
        false => run_with(&code, &host, Options::default()).unwrap().result,
    };
    assert_eq!(result, expected);
}

/// A resume marks read again what its run had read: the references recorded at its start, and
/// those a settled call recorded as shown, such as by `help()`. A call the journal holds marks
/// nothing by itself, since it may never have reached the read-first gate, and a resume whose
/// journal the runtime refuses marks nothing at all.
#[test_case(SHOWED_NOTHING, SHOWED_NOTHING, &[RECORDED_READ] ; "calls_that_showed_nothing")]
#[test_case(HELP_FIRST, HELP_FIRST, &[RECORDED_READ, HELP_MARK] ; "help_settled_before_the_crash")]
#[test_case(HELP_FIRST, OTHER_SNIPPET, &[] ; "a_resume_the_runtime_refuses")]
fn a_resume_restores_the_reads_its_run_had(code: &str, resumed_code: &str, expected: &[&str]) {
    let stored = Stored::new();
    let options = Options {
        record: Some(stored.record(CRASHED_CALL, &[CRASHED_CALL])),
        ..Options::default()
    };
    let run_id = crash_serving(code, &stored, READ, options, FakeHost::new(true));
    let resumed = FakeHost::new(false).0;
    resume_serving(resumed_code, &stored, run_id, Arc::clone(&resumed));
    assert_eq!(resumed.restored(), expected);
}

/// Writes `journal` through until it has kept `settlements` settlements, then loses every write,
/// as a crash right after the last of them would.
struct CrashAfter {
    journal: StoredJournal,
    settlements: usize,
}

impl JournalSink for CrashAfter {
    type Error = SessionError;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), SessionError> {
        match self.settlements {
            0 => Ok(()),
            _ => self.journal.issued(calls),
        }
    }

    fn started(&mut self, call: CallId, handle: &str) -> Result<(), SessionError> {
        match self.settlements {
            0 => Ok(()),
            _ => self.journal.started(call, handle),
        }
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), SessionError> {
        self.settled_reading(call, settlement, Vec::new())
    }

    fn finish(&mut self, _ending: &Ending) -> Result<(), SessionError> {
        Ok(())
    }
}

impl RunJournal for CrashAfter {
    fn end(&mut self, _ending: &Ending, _store: &str) -> Result<(), SessionError> {
        Ok(())
    }

    fn settled_reading(
        &mut self,
        call: CallId,
        settlement: &Settlement,
        read: Vec<String>,
    ) -> Result<(), SessionError> {
        let Some(left) = self.settlements.checked_sub(1) else {
            return Ok(());
        };
        self.settlements = left;
        self.journal.settled_reading(call, settlement, read)
    }
}

/// Runs `code` on `host` as a stored run whose journal keeps only its first `settlements`
/// settlements, and returns the run's id.
fn crash_after(code: &str, stored: &Stored, host: Arc<FakeHost>, settlements: usize) -> String {
    let host: Arc<dyn ScriptHost> = host;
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
        seed: 0,
        start_unix_ms: now_unix_micros() / MICROS_PER_MILLI,
        deadline_unix_ms: None,
        fingerprint: image.fingerprint().digest(),
        source: source_digest(&javascript),
        inputs: Some(inputs.to_json()),
        call_budget: Some(MAX_HOST_CALLS),
    };
    let run_id = ScriptRunId::generate().to_string();
    let record = stored.record(CRASHED_CALL, &[CRASHED_CALL]);
    let (journal, recorded) = smol::block_on(begin(record, run_id.clone(), start)).unwrap();
    let Inputs {
        store,
        namespaces,
        bindings,
        ..
    } = inputs;
    let run = Prepared {
        image,
        javascript,
        run_id: run_id.clone(),
        journal: recorded,
        journal_sink: Some(Box::new(CrashAfter {
            journal,
            settlements,
        })),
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
    smol::block_on(run.drive());
    run_id
}

/// A reference a call showed is journaled with that call's own settlement. A crash before the
/// refusal of a read-first call made beside `help()` leaves that call unread, so the resume makes
/// it again and it refuses again rather than run, whether or not `help()` settled first.
#[test_case(0, &[RECORDED_READ], &[HELP, GUARDED_MARK] ; "before_help_settled")]
#[test_case(1, &[RECORDED_READ, HELP_MARK], &[GUARDED_MARK] ; "after_help_settled")]
fn a_crash_between_settlements_keeps_only_what_the_settled_calls_showed(
    settled: usize,
    restored: &[&str],
    made_again: &[&str],
) {
    let code = format!(
        "const shown = help();\nconst guarded = stub.{GUARDED}().catch((error: HostError) => error.code);\nreturn [await shown, await guarded];"
    );
    let stored = Stored::new();
    let run_id = crash_after(&code, &stored, FakeHost::new(false).0, settled);
    let resumed = FakeHost::new(false).0;

    let (output, dispatched) = resume_serving(&code, &stored, run_id, Arc::clone(&resumed));

    assert_eq!(resumed.restored(), restored);
    assert_eq!(
        output.result,
        json!([HELP_TEXT, ErrorCode::ReadFirst.as_str()])
    );
    assert_eq!(dispatched, made_again);
}

/// A call reaching a namespace through an argument is made only when that namespace is one the
/// run started with, bound as it was then.
#[test_case(&[NAMESPACE, EXTRA], &[NAMESPACE, EXTRA], None ; "one_it_started_with")]
#[test_case(&[NAMESPACE], &[NAMESPACE, EXTRA], Some(UNSTARTED) ; "one_connected_since")]
#[test_case(&[NAMESPACE, EXTRA], &[NAMESPACE], Some(GONE) ; "one_gone_since")]
fn a_call_reaching_a_namespace_through_an_argument_is_checked_against_the_start(
    started: &[&str],
    resumed: &[&str],
    refused: Option<&str>,
) {
    let code = format!(
        "await stub.read();\ntry {{ return await stub.reach({EXTRA:?}); }} catch (error) {{ return (error as HostError).message; }}"
    );
    let (result, dispatched) = crash_then_resume(
        &code,
        FakeHost::serving(true, started),
        FakeHost::serving(false, resumed).0,
    );
    let read = format!("{NAMESPACE}.{READ}");
    let expected = match refused {
        Some(reason) => (json!(format!("`{EXTRA}` {reason}")), vec![read]),
        None => (json!(EXTRA), vec![read, format!("{NAMESPACE}.{REACH}")]),
    };
    assert_eq!((result, dispatched), expected);
}

/// A call named on a namespace is queued only when that namespace is one the run started with
/// and still has, checked here rather than left to the prelude.
#[test_case(&[NAMESPACE, EXTRA], &[], None ; "one_it_started_with")]
#[test_case(&[NAMESPACE], &[], Some(UNSTARTED) ; "one_it_did_not_start_with")]
#[test_case(&[NAMESPACE, EXTRA], &[EXTRA], Some(GONE) ; "one_gone_since")]
fn a_call_named_on_a_namespace_is_checked_against_the_start(
    started: &[&str],
    gone: &[&str],
    refused: Option<&str>,
) {
    let owned = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
    let started_with = StartedWith {
        namespaces: owned(started),
        bindings: BTreeMap::new(),
        gone: owned(gone),
    };
    let (host, _controls) = FakeHost::new(false);
    let mut calls = Calls::new(
        host,
        String::new(),
        started_with,
        None,
        Shown::default(),
        Shared::new(Store::default(), false),
    );
    let call = HostCall {
        id: FIRST_CALL,
        name: format!("{EXTRA}.{READ}"),
        args: NO_ARGUMENTS.to_owned(),
    };
    calls.admit(&call, None);
    let settled = calls.arrived.try_iter().find_map(|arrival| match arrival {
        Arrival::Settled(_, Err(rejection)) => Some(rejection),
        _ => None,
    });
    match refused {
        Some(reason) => {
            let rejection = settled.expect("refused before the host");
            assert!(
                rejection.contains(&format!("`{EXTRA}` {reason}")),
                "{rejection}"
            );
            assert!(calls.queued.is_empty());
        }
        None => assert_eq!((settled, calls.queued.len()), (None, 1)),
    }
}

/// A binding no namespace holds, as a shadowed app's, is gone once bound otherwise or dropped.
#[test_case(Some(json!(BOUND_FIRST)), false ; "bound_as_it_was")]
#[test_case(Some(json!(BOUND_SECOND)), true ; "bound_otherwise")]
#[test_case(None, true ; "dropped")]
fn a_binding_outside_the_namespaces_is_checked_against_the_start(now: Option<Value>, gone: bool) {
    let started = BTreeMap::from([(EXTRA.to_owned(), json!(BOUND_FIRST))]);
    let bound = now
        .map(|binding| BTreeMap::from([(EXTRA.to_owned(), binding)]))
        .unwrap_or_default();
    assert_eq!(
        gone_since(&[], &started, &[], &bound),
        gone.then(|| EXTRA.to_owned())
            .into_iter()
            .collect::<Vec<_>>()
    );
}

/// A context whose gateway runs snippets on the installed runtime, with `stub` an MCP server.
fn gateway_ctx() -> ToolContext {
    install(Arc::new(JsRunner::default()));
    let mut ctx = stub_ctx(&AgentMode::Build);
    let tools = [ECHO, WRITE].map(|tool| (format!("{NAMESPACE}.{tool}"), String::new()));
    let tools: Vec<(&str, &str)> = tools
        .iter()
        .map(|(name, description)| (name.as_str(), description.as_str()))
        .collect();
    ctx.mcp = Some(stub_session_replying(&tools, None));
    ctx
}

/// A resumed run keeps the deadline its journal recorded: one that passed while Caudra was
/// stopped ends the run before it starts, and one still ahead stops a snippet that never returns.
#[test_case(Duration::ZERO ; "already_passed")]
#[test_case(DEADLINE_LEFT ; "still_ahead")]
fn a_resumed_run_stops_at_its_recorded_deadline(left: Duration) {
    let stored = Stored::new();
    let code = format!("try {{ await stub.write(); }} catch {{}}\n{SPIN_UNTIL_STOPPED}");
    let run_id = crash(&code, &stored, WRITE);
    let ctx = gateway_ctx();
    let deadline = RunDeadline {
        timeout: RECORDED_TIMEOUT,
        at: SystemTime::now() + left,
    };
    let output = smol::block_on(future::or(
        gateway::resume(
            &ctx,
            stored.state_dir.clone(),
            run_id,
            code,
            Some(&deadline),
        ),
        async {
            Timer::after(DEADLINE).await;
            panic!("{NOT_STOPPED}")
        },
    ));
    assert_eq!(
        output.outcome,
        CodeOutcome::TimedOut {
            after_secs: RECORDED_TIMEOUT.as_secs()
        }
    );
}

/// Which runs of the real gateway, with `stub` an MCP server, outside text may have reached.
#[test_case("return 1;", false ; "plain_compute")]
#[test_case("return await help();", false ; "the_help_index")]
#[test_case("return await help(\"browser\");", false ; "a_modules_page")]
#[test_case("return await help(\"computer.exec\");", false ; "a_calls_page")]
#[test_case("return await help(\"stub\");", true ; "a_servers_page")]
#[test_case("return await history.sessions().catch(() => null);", false ; "a_local_module")]
#[test_case("return await (stub as any).echo({}).catch(() => null);", true ; "a_servers_tool")]
#[test_case("return await mcp.servers();", true ; "the_mcp_module")]
#[test_case("await history.sessions().catch(() => null); return await mcp.servers();", true ; "a_local_and_an_external_module")]
#[test_case("return await Promise.allSettled([computer.list(), computer.images()]);", false ; "only_exempt_calls")]
#[test_case("return await Promise.allSettled([computer.list(), computer.start(\"box\")]);", true ; "an_exempt_and_a_screened_call")]
fn a_run_is_external_once_it_makes_a_call_that_may_hold_outside_text(code: &str, external: bool) {
    let ctx = gateway_ctx();
    let output = smol::block_on(gateway::run(&ctx, code.to_owned(), false, DEADLINE));
    assert_eq!(output.outcome, CodeOutcome::Completed, "{output:?}");
    assert_eq!(output.external, external);
}

/// Reopens the session of a run a crash cut off at `stub.write()`, whose open call says it was
/// given `snippet`, as a load and its resume do, with `stub` an MCP server of the gateway: the
/// reports the session received, and how many runs the next load still finds.
fn reopen(snippet: &str) -> (Vec<String>, usize) {
    reopen_under(snippet, &gateway_ctx())
}

fn reopen_under(snippet: &str, ctx: &ToolContext) -> (Vec<String>, usize) {
    let stored = Stored::new();
    crash(WRITE_IN_FLIGHT, &stored, WRITE);
    let database = SessionDatabase::open(&stored.state_dir).unwrap();
    let load = || interrupted_runs(&database, stored.session, &HashSet::new()).unwrap();
    let work = RestoredWork {
        code_runs: load(),
        ..RestoredWork::default()
    };
    let open = DanglingCall {
        call_id: CRASHED_CALL.to_owned(),
        tool: CODE_TOOL_NAME.to_owned(),
        input: json!({ (CODE_FIELD): snippet }),
    };
    let (resumes, abandoned) = plan(&work, &[open]);
    assert!(abandoned.is_empty(), "{abandoned:?}");
    let mailbox = SessionMailbox::register(stored.session);
    for code_resume in resumes {
        smol::block_on(resume::resume(
            ctx,
            stored.state_dir.clone(),
            stored.session,
            code_resume,
        ));
    }
    let reports = mailbox
        .drain()
        .iter()
        .filter_map(|report| report.first_text_content().map(str::to_owned))
        .collect();
    let owed = owed_reports(&database, stored.session).unwrap();
    assert!(
        owed.is_empty(),
        "a delivered report is owed again: {owed:?}"
    );
    (reports, load().len())
}

/// A run a crash cut off resumes once its session loads, reports its result once, and leaves
/// nothing for the next load.
#[test]
fn an_abandoned_run_resumes_on_load_and_reports_once() {
    let (reports, left) = reopen(WRITE_IN_FLIGHT);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains(INTERRUPTED), "{reports:?}");
    assert_eq!(left, 0);
}

/// A resumed run's result is screened before its report is kept, so neither the mail nor a report a
/// closed session leaves owed holds what screening withheld.
#[test_case(true ; "mailed_to_a_live_session")]
#[test_case(false ; "kept_for_the_next_load")]
fn a_flagged_result_of_a_resumed_run_is_withheld_from_its_report(live: bool) {
    let stored = Stored::new();
    let run_id = crash(WRITE_IN_FLIGHT, &stored, WRITE);
    let ctx = gateway_ctx();
    let (decisions, _) = screening(stored.state_dir.path(), Some(FeatureMode::Enforce), FLAGGED);
    ctx.permissions.set_decisions(Some(decisions.clone()));
    let mailbox = live.then(|| SessionMailbox::register(stored.session));
    smol::block_on(resume::resume(
        &ctx,
        stored.state_dir.clone(),
        stored.session,
        CodeResume {
            call_id: CRASHED_CALL.to_owned(),
            run_id,
            code: WRITE_IN_FLIGHT.to_owned(),
            deadline: None,
        },
    ));
    let reports: Vec<String> = match mailbox {
        Some(mailbox) => mailbox
            .drain()
            .iter()
            .filter_map(|report| report.first_text_content().map(str::to_owned))
            .collect(),
        None => {
            let database = SessionDatabase::open(&stored.state_dir).unwrap();
            owed_reports(&database, stored.session)
                .unwrap()
                .into_iter()
                .map(|owed| owed.report)
                .collect()
        }
    };
    let [report] = &reports[..] else {
        panic!("{reports:?}");
    };
    assert!(report.contains(WITHHELD), "{report}");
    assert!(!report.contains(INTERRUPTED), "{report}");
    assert!(decisions.taint().flagged);
}

/// A resume the runtime refuses, here because the snippet is not the one the run started on,
/// still reports once and says why, and finishes the run.
#[test]
fn a_refused_resume_reports_why_and_finishes_the_run() {
    let (reports, left) = reopen(OTHER_SNIPPET);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains(SOURCE_CHANGED), "{reports:?}");
    assert_eq!(left, 0);
}

#[test]
fn the_clock_reads_the_same_across_a_resume() {
    let code = "const before = Date.now();\nawait stub.echo(1);\nconst after = Date.now();\nawait stub.read();\nreturn [before, after];";
    let stored = Stored::new();
    let run_id = crash(code, &stored, READ);
    let database = SessionDatabase::open(&stored.state_dir).unwrap();
    let row = database.load_script_run(&run_id).unwrap().unwrap();
    let start: StartRecord = serde_json::from_str(&row.start).unwrap();
    let echoed = database.load_script_calls(&run_id).unwrap()[0]
        .settlement
        .clone()
        .unwrap();
    let (output, _) = resume(code, &stored, run_id);
    assert_eq!(
        output.result,
        json!([
            start.start_unix_ms,
            echoed.at_unix_micros / MICROS_PER_MILLI
        ])
    );
}

/// Through the real gateway: `help()` answers, and a call the user's rules deny rejects with
/// `PermissionError` where it was awaited.
#[test]
fn the_gateway_serves_help_and_refuses_what_permissions_deny() {
    install(Arc::new(JsRunner::default()));
    const TOOL: &str = "stub.lookup";
    let dir = TempDir::new().unwrap();
    let config = PermissionsConfig {
        rules: vec![PermissionRule {
            tool: ToolKey::parse(TOOL).unwrap(),
            scope: None,
            effect: Effect::Deny,
        }],
        ..Default::default()
    };
    let permissions = Arc::new(PermissionManager::new_nonpersistent(
        config,
        dir.path().to_path_buf(),
        Arc::default(),
    ));
    permissions.set_session_mode(Some(PermissionMode::Yolo));
    let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
    ctx.mcp = Some(stub_session_replying(&[(TOOL, "")], None));
    let code = "const index = await help();\ntry { await (stub as any).lookup({}); return null; } catch (error) { return [index.length > 0, (error as Error).name, (error as Error).message]; }";
    let output = smol::block_on(gateway::run(&ctx, code.to_owned(), false, DEADLINE));
    let result: Value = serde_json::from_str(output.result.as_deref().unwrap()).unwrap();
    assert_eq!(result[0], json!(true), "{result}");
    assert_eq!(result[1], json!("PermissionError"));
    assert!(
        result[2]
            .as_str()
            .is_some_and(|message| message.starts_with(PERMISSION_DENIED_PREFIX)),
        "{result}"
    );
}

/// A learner's or dreamer's run belongs to no stored conversation, so it keeps no journal: one
/// under a session that is not saved, or was deleted while the run went on, still runs, and one
/// under a saved session leaves nothing in it.
#[test_case(false ; "an_unsaved_session")]
#[test_case(true ; "a_saved_session")]
fn a_background_run_keeps_no_journal(saved: bool) {
    install(Arc::new(JsRunner::default()));
    let state = StateDir::resolve().unwrap();
    let session = match saved {
        true => {
            let mut session = StoredSession::new(MODEL, CWD);
            session.save(&state).unwrap();
            session.id
        }
        false => SessionId::generate(),
    };
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.session_id = Some(SessionRef::from_id(session));
    ctx.tool_use_id = Some(CRASHED_CALL.to_owned());
    ctx.config.background_run = true;

    let output = smol::block_on(gateway::run(
        &ctx,
        OTHER_SNIPPET.to_owned(),
        false,
        DEADLINE,
    ));

    assert_eq!(output.outcome, CodeOutcome::Completed, "{output:?}");
    assert_eq!(output.result.as_deref(), Some("2"));
    let stored = SessionDatabase::open(&state)
        .unwrap()
        .newest_script_store(session, ScriptSurface::Code, &[CRASHED_CALL.to_owned()])
        .unwrap();
    assert_eq!(stored, None);
}

#[test]
fn the_gateway_turns_options_into_keywords() {
    let ctx = stub_ctx(&AgentMode::Build);
    let modules: Vec<Arc<dyn crate::code::module::HostModule>> =
        vec![Arc::new(crate::code::history::HistoryModule::new(None))];
    let gateway = gateway::Gateway::new(ctx, modules);
    let call = gateway.javascript_call(
        Some("history"),
        "search",
        vec![json!("flaky"), json!({"limit": 5}), Value::Null],
    );
    assert_eq!(
        (call.args, call.kwargs),
        (
            vec![json!("flaky")],
            json!({"limit": 5}).as_object().unwrap().clone()
        )
    );
}

/// A call carries the smallest `withTimeout()` around it, and only when the scope's function
/// starts it before its first `await`: calls beside the scope and after that `await` carry none.
#[test]
fn a_timeout_reaches_only_the_calls_its_function_starts() {
    let (outer, inner) = (OUTER_TIMEOUT.as_secs_f64(), INNER_TIMEOUT.as_secs_f64());
    let code = format!(
        "const outside = stub.echo(0);\nawait withTimeout({outer}, async () => {{\n  await Promise.all([stub.echo(1), withTimeout({inner}, () => Promise.all([stub.echo(2), withTimeout({outer}, () => stub.echo(3))]))]);\n  await stub.echo(4);\n}});\nawait outside;\nreturn await stub.echo(5);"
    );
    let (host, _controls) = FakeHost::new(false);
    let output = run_with(&code, &host, Options::default()).unwrap();
    assert_eq!(output.status, ScriptStatus::Completed, "{output:?}");
    let (outer, inner) = (Some(OUTER_TIMEOUT), Some(INNER_TIMEOUT));
    assert_eq!(host.timeouts(), [None, outer, inner, inner, None, None]);
}

#[test]
fn a_calls_timeout_ends_by_the_runs_deadline() {
    let (host, _controls) = FakeHost::new(false);
    let options = Options {
        timeout: Some(DEADLINE),
        ..Options::default()
    };
    let code = format!(
        "return await withTimeout({}, () => stub.echo(1));",
        DEADLINE.as_secs() * 2
    );
    run_with(&code, &host, options).unwrap();
    let [Some(timeout)] = host.timeouts()[..] else {
        panic!("{:?}", host.timeouts());
    };
    assert!(timeout <= DEADLINE, "{timeout:?}");
}

#[test_case("0" ; "zero")]
#[test_case("-1" ; "negative")]
#[test_case("NaN" ; "not_a_number")]
#[test_case("Infinity" ; "infinite")]
#[test_case("\"1\" as any" ; "a_string")]
fn a_timeout_takes_a_positive_number_of_seconds(seconds: &str) {
    let code = format!(
        "try {{ await withTimeout({seconds}, () => stub.echo(1)); return null; }} catch (error) {{ return [(error as Error).name, (error as Error).message]; }}"
    );
    let (host, _controls) = FakeHost::new(false);
    let output = run_with(&code, &host, Options::default()).unwrap();
    assert_eq!(output.result, json!([TYPE_ERROR, SECONDS_REFUSED]));
    assert!(host.dispatched().is_empty());
}

#[test_case("async () => { await null; return stub.echo(1); }" ; "a_call_after_an_await")]
#[test_case("() => Promise.resolve(1)" ; "no_call")]
fn a_timeout_whose_function_starts_no_call_throws(start: &str) {
    let code = format!(
        "try {{ await withTimeout(1, {start}); return null; }} catch (error) {{ return [(error as Error).name, (error as Error).message]; }}"
    );
    assert_eq!(completed(&code), json!([TYPE_ERROR, NONE_TIMED]));
}

/// A call that timed out is settled in the journal, so a resume feeds its rejection back rather
/// than make it again.
#[test]
fn a_timed_out_call_is_not_made_again_on_resume() {
    let code = format!(
        "const timed = await withTimeout({}, () => stub.write()).catch((error: HostError) => error.code);\nconst read = await stub.read();\nreturn [timed, read];",
        INNER_TIMEOUT.as_secs_f64()
    );
    let stored = Stored::new();
    let run_id = crash(&code, &stored, READ);
    let (output, dispatched) = resume(&code, &stored, run_id);
    assert_eq!(output.result, json!([ErrorCode::Timeout.as_str(), READ]));
    assert_eq!(dispatched, [format!("{NAMESPACE}.{READ}")]);
}
