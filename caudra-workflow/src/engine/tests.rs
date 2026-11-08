use std::collections::VecDeque;
use std::iter;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_lock::OnceCell;
use serde_json::{Value, json};
use test_case::test_case;
use workcell_js_runtime::{
    CallId, CallState, Ending, Entry, Image, Journal, JournalError, JournalSink, Settlement,
    StopHandle,
};

use super::*;
use crate::decision::{
    CANDIDATE_FIELD, INSTRUCTIONS_FIELD, MAX_RERANK_BATCH, NOUL, RERANK_ANSWER_MISSING,
    RERANK_CANDIDATES_TYPE, RERANK_IRRELEVANT, RERANK_QUERY_TYPE, RERANK_RELEVANT,
    RERANK_STATEMENT, RERANK_THRESHOLD_RANGE, RERANK_TOP_K_TYPE, TYPE_FIELD, candidate_id,
};
use crate::host::{
    AgentRequest, AgentResult, CapabilityMode, DecisionRequest, DecisionResult, HostRequest,
    ModelJob,
};
use crate::run::PauseKind;
use crate::script::UNKNOWN_RERANK_OPTION;
use crate::validate::silent;
use crate::{DEEP_RESEARCH_SOURCE, REVIEW_CHANGES_SOURCE, ROOT_CAUSE_SOURCE};

const META: &str = r#"export const meta = { name: "t", description: "d" };"#;
const SEED: u64 = 7;
/// Where `Error` starts in `throw new Error(...)`.
const THROWN_COLUMN: u32 = 11;
/// Where `agent` starts in `const found = await agent(...)`.
const AGENT_COLUMN: u32 = 21;
const START_UNIX_MS: u64 = 1_700_000_000_000;
const SCRATCH_ROOT: &str = "/scratch";
const PHASE_PREFIX: &str = "phase:";
const LOG_PREFIX: &str = "log:";
const TEST_AGENT_BUDGET: u32 = 16;
const MUST_NOT_CALL: &str = "must not be called";
const DECISION_MODEL: &str = "test-decision-model";
const DECISION_TIMEOUT_MS: u64 = 400;
const READY: &str = r#"[{ type: "predicate", name: "ready", instructions: "Ready?" }]"#;
const HOST_CALL_LIMIT: &str = "host calls";
const CAUGHT: &str = "caught";
const AFTER_CATCH: &str = "after the catch";
const HOST_AFTER_TERMINAL: &str = "a caught terminal must stop every later host call";
const DIVERGENCE: &str = "does not match the journal";
const TYPE_ERROR: &str = "TS2322";
const COMPUTE_BUDGET: &str = "compute budget";
const COMPUTED_TOO_LONG: &str = "computed for longer";
const RESULT_TOO_LARGE: &str = "the result is";
const LOG_LIMIT: &str = "log limits";
const BUDGET_COUNTS_ISSUED: &str =
    "budget() counts every agent the script asked for, one per Promise.all item";
const BUDGET_SURVIVES_REPLAY: &str =
    "a branch on budget() must read the same on a replay, which re-issues without dispatching";
const NO_DUPLICATE_AGENTS: &str =
    "a resume redispatches only the calls in flight when the attempt ended, never a settled one";
const FAILURE_RETRIED: &str =
    "an uncaught failure leaves its call unsettled, so a resume runs it again";
const CAUGHT_FAILURE_KEPT: &str =
    "a failure the script caught and moved past is journaled, so a resume does not rerun it";
const ONE_BATCH: &str = "agent calls started together reach the host as one batch";
const BUDGET_BODY: &str = r#"
    await agent("one");
    await Promise.all([agent("a"), agent("b")]);
    const b = budget();
    return [b.issued, b.limit, b.remaining];"#;
const BUDGET_BRANCH_BODY: &str = r#"
    await Promise.all([agent("a"), agent("b")]);
    const wide = budget().remaining > 15;
    await agent(wide ? "wide" : "narrow");
    return wide;"#;
const JOURNALED_BODY: &str = r#"
    phase("A");
    const one = await agent("one");
    log("x");
    const pair = await Promise.all([agent("two"), agent("three")]);
    const path = await write_scratch_file("r.md", "content");
    return [one.output, pair[0].output, pair[1].output, path];"#;
const FAN_OUT_BODY: &str = r#"
    const first = await agent("first");
    const all = await Promise.all(["a", "b", "c"].map((prompt) => agent(prompt)));
    return [first.output, ...all.map((result) => result.output), all[0].agent_id];"#;
const FLAKY: &str = "flaky";
const SURVEYOR: &str = "change-surveyor";
const REVIEWER_PREFIX: &str = "reviewer-";
const REFUTER_PREFIX: &str = "refuter-";
const REVIEW_WRITER: &str = "review-writer";
const SECURITY_DIMENSION: &str = "security";
const BLOCKER_SEVERITY: &str = "blocker";
const DIMENSION_COUNT: usize = 5;
const FINDINGS_OPEN: &str = "<findings-json>\n";
const FINDINGS_CLOSE: &str = "\n</findings-json>";
const CHANGE_SUMMARY: &str = "It rewrote the parser.";
const REVIEW_BODY: &str = "### blocker: src/security.rs:1\n\nThe parser trusts its input.";
const UNCHALLENGED_NOTE: &str = "unchallenged claim";
const RANKED_BY_SEVERITY: &str = "surviving findings are ordered blocker first";
const REFUTED_ARE_DROPPED: &str = "a finding a refuter ruled refuted never reaches the report";
const UNCHALLENGED_ARE_KEPT: &str =
    "a budget too small to refute keeps every finding and says they went unchallenged";
const UNREADABLE_SUMMARY: &str = "git reported no change to review.";
const UNREVIEWED_STATUS: &str = "unreviewed";
const NOTHING_READ_DISPATCHES_NOBODY: &str =
    "a surveyor that could read nothing must stop the run before any reviewer is paid for";
const NOTHING_READ_IS_NOT_A_PASS: &str =
    "a run that reviewed nothing must not read as a change that passed review";
const CLEAN_VERDICT: &str = "**Verdict: no findings**";
const GAPS_VERDICT: &str = "**Verdict: reviewed with gaps**";
const PARTIAL_VERDICT_MARKER: &str = "(partial review)";
const PARTIAL_EVIDENCE_MARKER: &str = "(partial evidence)";
const PARTIAL_IS_SAID_UP_FRONT: &str =
    "a review with a hole in its coverage must say so in the verdict, not only in a footnote";
const EVIDENCE_PREFIX: &str = "evidence-";
const HYPOTHESIS_PREFIX: &str = "hypothesis-";
const DIAGNOSIS_WRITER: &str = "diagnosis-writer";
const REFUTED_STANCE: &str = "the-boundary";
const STRAND_COUNT: usize = 4;
const STANCE_COUNT: usize = 3;
const CAUSES_OPEN: &str = "<causes-json>\n";
const CAUSES_CLOSE: &str = "\n</causes-json>";
const DIAGNOSIS_BODY: &str = "The config loader reads the key before the file is parsed.";
const UNREFUTED_NOTE: &str = "not whether it survives scrutiny";
const RANKED_BY_CONVERGENCE: &str = "the cause the most refuters upheld is ranked first";
const REFUTED_STANCE_IS_DROPPED: &str = "a cause every refuter ruled out never reaches the report";
const UNREFUTED_ARE_KEPT: &str =
    "a budget too small to refute keeps every cause and says none was challenged";
const PLANNER: &str = "research-planner";
const RESEARCHER_PREFIX: &str = "researcher-";
const VERIFIER_PREFIX: &str = "evidence-verifier-";
const SYNTHESIZER: &str = "report-synthesizer";
const PACKET_OPEN: &str = "<candidate-claims-json>\n";
const PACKET_CLOSE: &str = "\n</candidate-claims-json>";
const REPORT_BODY: &str =
    "<report-body>Answer [S1] [S2].\n\n### Detail\nMore [S3] [S4].</report-body>";
const SOURCES_HEADING: &str = "## Sources";
const REPORT_FILE: &str = "report.md";
const DEFAULT_NOUL: f64 = 0.75;
const RERANK_QUERY: &str = "where parse errors are reported";
const RERANK_BODY: &str = "return await rerank(args.query, args.candidates, args.options);";
const RERANK_INDICES_BODY: &str =
    "return (await rerank(args.query, args.candidates, args.options)).map((entry) => entry.index);";
const UNSCORED: &str = "unscored";
const BEST: &str = "0.9";
const MIDDLE: &str = "0.5";
const WORST: &str = "0.2";
const OUT_OF_RANGE: &str = "1.5";
const CANDIDATE_PATH: &str = "src/parser.rs";
const CANDIDATE_LINE: i64 = 42;
const DECISION_ARGS_BODY: &str = "return await decide(args.state, args.questions, args.options);";
const LONG_QUESTION_ID: &str = "an_identifier_of_25_chars";
const SECRET_QUESTION_ID: &str = "token=workflow-test-secret";
const LOW_POLLS: u64 = 1_000;
const SHORT_GUEST_TIME: Duration = Duration::from_millis(100);
const FEW_HOST_CALLS: u32 = 2;
const SMALL_OUTPUT_BYTES: usize = 8;
const FEW_LOG_ENTRIES: u64 = 2;

static LOW_POLLS_IMAGE: OnceCell<Image> = OnceCell::new();
static SHORT_GUEST_TIME_IMAGE: OnceCell<Image> = OnceCell::new();
static FEW_HOST_CALLS_IMAGE: OnceCell<Image> = OnceCell::new();

type Responder =
    Box<dyn Fn(CallKey, &AgentRequest) -> Result<AgentResult, HostError> + Send + Sync>;

#[derive(Default)]
struct Recorded {
    replies: VecDeque<(CallKey, HostReply)>,
    delivered: usize,
    batches: Vec<Vec<CallKey>>,
    requests: Vec<(CallKey, AgentRequest)>,
    decisions: Vec<(CallKey, DecisionRequest)>,
    labels: Vec<String>,
    emissions: Vec<String>,
    scratch: Vec<(String, String)>,
    stop: Option<StopHandle>,
}

/// Answers each batch of calls in reverse, so a script only sees results in the order it asked
/// for them when the engine keeps that order itself.
struct FakeHost {
    respond: Responder,
    decision_error: Option<HostError>,
    /// The host stops answering after this many replies, as an attempt abandoned mid-call.
    abandon_after: Option<usize>,
    /// The user cancels as soon as the first calls start.
    cancel_on_start: bool,
    recorded: Mutex<Recorded>,
}

fn agent_result(agent_id: String, success: bool, output: Value) -> AgentResult {
    AgentResult {
        agent_id,
        success,
        output,
        cancelled: false,
        tokens_used: 10,
        duration_ms: 5,
    }
}

impl FakeHost {
    fn new(respond: Responder) -> Self {
        Self {
            respond,
            decision_error: None,
            abandon_after: None,
            cancel_on_start: false,
            recorded: Mutex::default(),
        }
    }

    fn echo() -> Self {
        Self::new(Box::new(|key, request| {
            Ok(agent_result(
                format!("agent-{key}"),
                true,
                Value::String(request.prompt.clone()),
            ))
        }))
    }

    fn failing(error: HostError) -> Self {
        Self::new(Box::new(move |_, _| Err(error.clone())))
    }

    fn recorded(&self) -> MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn requests(&self) -> Vec<(CallKey, AgentRequest)> {
        self.recorded().requests.clone()
    }

    fn prompts(&self) -> Vec<(CallKey, String)> {
        self.requests()
            .into_iter()
            .map(|(key, request)| (key, request.prompt))
            .collect()
    }

    fn decisions(&self) -> Vec<(CallKey, DecisionRequest)> {
        self.recorded().decisions.clone()
    }

    fn emissions(&self) -> Vec<String> {
        self.recorded().emissions.clone()
    }

    fn phases(&self) -> Vec<String> {
        self.emissions()
            .into_iter()
            .filter_map(|emission| emission.strip_prefix(PHASE_PREFIX).map(str::to_owned))
            .collect()
    }

    fn scratch(&self) -> Vec<(String, String)> {
        self.recorded().scratch.clone()
    }

    fn decision(&self, request: &DecisionRequest) -> HostReply {
        if let Some(error) = &self.decision_error {
            return Err(error.clone());
        }
        let answers = request
            .questions
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, question)| {
                (
                    id.clone(),
                    json!({ TYPE_FIELD: NOUL, NOUL: fake_noul(question) }),
                )
            })
            .collect();
        Ok(json!(DecisionResult {
            answers: Value::Object(answers),
            model: request
                .model
                .clone()
                .unwrap_or_else(|| DECISION_MODEL.into()),
        }))
    }
}

impl WorkflowHost for FakeHost {
    fn start(&self, calls: Vec<(CallKey, HostRequest)>) {
        let mut replies = Vec::with_capacity(calls.len());
        let mut keys = Vec::with_capacity(calls.len());
        for (key, request) in calls {
            keys.push(key);
            let reply = match request {
                HostRequest::Agent(request) => {
                    self.recorded().requests.push((key, request.clone()));
                    (self.respond)(key, &request).map(|result| json!(result))
                }
                HostRequest::Decision { request, label } => {
                    let mut recorded = self.recorded();
                    recorded.decisions.push((key, request.clone()));
                    recorded.labels.push(label);
                    drop(recorded);
                    self.decision(&request)
                }
                HostRequest::ScratchFile { name, content } => {
                    let path = format!("{SCRATCH_ROOT}/{name}");
                    self.recorded().scratch.push((name, content));
                    Ok(Value::String(path))
                }
            };
            replies.push((key, reply));
        }
        let mut recorded = self.recorded();
        recorded.batches.push(keys);
        recorded.replies.extend(replies.into_iter().rev());
        if self.cancel_on_start
            && let Some(stop) = &recorded.stop
        {
            stop.stop();
        }
    }

    fn next(&self) -> Option<(CallKey, HostReply)> {
        let mut recorded = self.recorded();
        if self.abandon_after == Some(recorded.delivered) {
            return None;
        }
        recorded.delivered += 1;
        recorded.replies.pop_front()
    }

    fn phase(&self, title: &str) {
        self.recorded()
            .emissions
            .push(format!("{PHASE_PREFIX}{title}"));
    }

    fn log(&self, message: &str) {
        self.recorded()
            .emissions
            .push(format!("{LOG_PREFIX}{message}"));
    }

    fn watch(&self, stop: StopHandle) {
        self.recorded().stop = Some(stop);
    }
}

fn fake_noul(question: &Value) -> f64 {
    question[INSTRUCTIONS_FIELD][CANDIDATE_FIELD]
        .as_str()
        .and_then(|candidate| candidate.parse().ok())
        .unwrap_or(DEFAULT_NOUL)
}

/// Keeps a run's journal where the next attempt can read it back, as storage would.
#[derive(Clone)]
struct Memory(Arc<Mutex<Journal>>);

impl Memory {
    fn journal(&self) -> Journal {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl JournalSink for Memory {
    type Error = JournalError;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), JournalError> {
        let mut journal = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for (call, entry) in calls {
            journal.issue(*call, entry.clone())?;
        }
        Ok(())
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), JournalError> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .settle(call, settlement.clone())
    }

    fn finish(&mut self, _ending: &Ending) -> Result<(), JournalError> {
        Ok(())
    }
}

fn script(body: &str) -> String {
    format!("{META}\n{body}")
}

fn program(source: &str) -> Program {
    smol::block_on(Program::check(source, &silent()))
        .unwrap_or_else(|error| panic!("the script must check: {error}"))
}

fn limited(body: &str, cell: &'static OnceCell<Image>, limits: EngineLimits) -> Program {
    smol::block_on(program(&script(body)).rebased(cell, limits)).expect("the image prepares")
}

/// One attempt of `program` from `journal`, or from scratch when it is `None`, and the journal it
/// left behind.
fn attempt(
    program: &Program,
    args: Value,
    journal: Option<Journal>,
    host: &Arc<FakeHost>,
    agent_budget: u32,
) -> (WorkflowOutcome, Journal) {
    let journal =
        journal.unwrap_or_else(|| Journal::new(program.start_record(SEED, START_UNIX_MS)));
    let memory = Memory(Arc::new(Mutex::new(journal.clone())));
    let host: Arc<dyn WorkflowHost> = host.clone();
    let outcome = program.run(RunParams {
        args,
        journal,
        sink: memory.clone(),
        host,
        agent_budget,
    });
    (outcome, memory.journal())
}

fn run_with(body: &str, args: Value, host: &Arc<FakeHost>) -> (WorkflowOutcome, Journal) {
    attempt(&program(&script(body)), args, None, host, TEST_AGENT_BUDGET)
}

fn run(body: &str, host: &Arc<FakeHost>) -> WorkflowOutcome {
    run_with(body, json!({ "objective": "test" }), host).0
}

fn resume(body: &str, args: Value, journal: Journal, host: &Arc<FakeHost>) -> WorkflowOutcome {
    attempt(
        &program(&script(body)),
        args,
        Some(journal),
        host,
        TEST_AGENT_BUDGET,
    )
    .0
}

fn failure_message(outcome: WorkflowOutcome) -> String {
    match outcome {
        WorkflowOutcome::Failed(message) => message,
        other => panic!("expected Failed, got {other:?}"),
    }
}

/// How a failure names its line and column in the script.
fn placed(line: u32, column: u32) -> String {
    format!("(line {line}, column {column})")
}

fn caught_message(outcome: WorkflowOutcome) -> String {
    match outcome {
        WorkflowOutcome::Completed(Value::String(message)) => message,
        other => panic!("expected a caught error, got {other:?}"),
    }
}

fn issued_calls(journal: &Journal) -> Vec<CallKey> {
    journal
        .entries()
        .filter(|(_, entry)| entry.state == CallState::Issued)
        .map(|(call, _)| key_of(call))
        .collect()
}

fn rerank_args(candidates: &[&str], options: Value) -> Value {
    json!({ "query": RERANK_QUERY, "candidates": candidates, "options": options })
}

fn question_ids(request: &DecisionRequest) -> Vec<String> {
    request
        .questions
        .as_object()
        .map(|questions| questions.keys().cloned().collect())
        .unwrap_or_default()
}

fn spilled_candidates(count: usize) -> Vec<&'static str> {
    let mut candidates = vec![UNSCORED; count - 1];
    candidates.push(BEST);
    candidates
}

fn spilled_ranking(count: usize) -> Vec<usize> {
    iter::once(count - 1).chain(0..count - 1).collect()
}

fn decision_options() -> Value {
    json!({ "model": DECISION_MODEL, "timeout_ms": DECISION_TIMEOUT_MS })
}

fn ready_questions() -> Value {
    json!([{ "type": "predicate", "name": "ready", "instructions": "Ready?" }])
}

fn decision_args(state: Value, questions: Value, options: Value) -> Value {
    json!({ "state": state, "questions": questions, "options": options })
}

#[test]
fn a_type_error_blocks_the_start_at_its_line_and_column() {
    let source = script("const count: number = \"three\";\nreturn count;");
    let error = smol::block_on(Program::check(&source, &silent()))
        .err()
        .expect("a type error refuses the script");
    let EngineError::Check(diagnostics) = error else {
        panic!("expected a check error, got {error:?}");
    };
    assert!(diagnostics.contains(TYPE_ERROR), "{diagnostics}");
    assert!(diagnostics.starts_with("2:7"), "{diagnostics}");
    assert!(smol::block_on(Program::strip(&source, &silent())).is_ok());
}

#[test_case(r#"await agent("p", { capability_mode: "nonsense" });"#; "unknown_capability_mode")]
#[test_case(r#"await agent("p", { bogus: 1 });"#; "unknown_agent_option")]
#[test_case(r#"await decide(args, [{ type: "predicate", name: "q" }]);"#; "question_without_instructions")]
#[test_case(r#"await write_scratch_file("r.md");"#; "missing_argument")]
fn the_declarations_refuse_misuse_of_the_host_api(body: &str) {
    assert!(matches!(
        smol::block_on(Program::check(&script(body), &silent())),
        Err(EngineError::Check(_))
    ));
}

#[test_case("typeof setTimeout"; "set_timeout")]
#[test_case("typeof fetch"; "fetch")]
#[test_case("typeof require"; "require")]
#[test_case("typeof process"; "process")]
#[test_case("typeof console"; "console")]
fn the_guest_has_no_ambient_capabilities(probe: &str) {
    let body = format!(
        "const g: any = globalThis;\nreturn {};",
        probe.replace("typeof ", "typeof g.")
    );
    assert_eq!(
        run(&body, &Arc::new(FakeHost::echo())),
        WorkflowOutcome::Completed(json!("undefined"))
    );
}

#[test_case(None, None; "defaults")]
#[test_case(Some(DECISION_MODEL), Some(DECISION_TIMEOUT_MS); "options")]
fn decision_options_reach_host(model: Option<&str>, timeout_ms: Option<u64>) {
    let host = Arc::new(FakeHost::echo());
    let options = match model {
        Some(_) => decision_options(),
        None => Value::Null,
    };
    let state = json!({ "objective": "test" });
    let ready = json!({ "type": "predicate", "name": "ready", "probability": DEFAULT_NOUL });
    assert_eq!(
        run_with(
            DECISION_ARGS_BODY,
            decision_args(state.clone(), ready_questions(), options),
            &host
        )
        .0,
        WorkflowOutcome::Completed(json!({
            "model": DECISION_MODEL,
            "answers": [ready],
            "by_name": { "ready": ready },
        }))
    );
    let decisions = host.decisions();
    assert_eq!(decisions.len(), 1);
    let (key, request) = &decisions[0];
    assert_eq!(*key, CallKey::FIRST);
    assert_eq!(request.state, state);
    assert_eq!(request.model.as_deref(), model);
    assert_eq!(request.timeout_ms, timeout_ms);
    assert!(host.requests().is_empty());
}

#[test_case(json!({ "unexpected": true }); "unknown")]
#[test_case(json!({ "model": 1 }); "model_type")]
#[test_case(json!({ "model": " " }); "model_empty")]
#[test_case(json!({ "timeout_ms": 0 }); "timeout_zero")]
#[test_case(json!({ "timeout_ms": -1 }); "timeout_negative")]
#[test_case(json!({ "timeout_ms": 1.5 }); "timeout_float")]
#[test_case(json!({ "timeout_ms": "400" }); "timeout_string")]
#[test_case(json!("options"); "not_an_object")]
fn invalid_decision_options_are_catchable_without_host_call(options: Value) {
    let host = Arc::new(FakeHost::echo());
    let body = format!(
        "try {{ await decide(args.state, {READY}, args.options); }} catch (error) {{ return true; }}\nreturn false;"
    );
    assert_eq!(
        run_with(
            &body,
            json!({ "state": "state", "options": options }),
            &host
        )
        .0,
        WorkflowOutcome::Completed(json!(true))
    );
    assert!(host.decisions().is_empty());
}

#[test_case(json!({ "state": null, "questions": [{ "type": "predicate", "name": "q", "instructions": "Ready?" }] }); "missing_input")]
#[test_case(json!({ "state": "state", "questions": { "q": { "type": "noul", "instructions": "Ready?" } } }); "internal_questions_map")]
#[test_case(json!({ "state": "state", "questions": [{ "type": "choice", "name": "q", "instructions": "Route?", "choices": [] }] }); "no_choices")]
fn invalid_decision_requests_do_not_reach_host(args: Value) {
    let host = Arc::new(FakeHost::echo());
    let body = "try { await decide(args.state, args.questions); } catch (error) { return true; }\nreturn false;";
    assert_eq!(
        run_with(body, args, &host).0,
        WorkflowOutcome::Completed(json!(true))
    );
    assert!(host.decisions().is_empty());
}

#[test]
fn decision_replay_uses_committed_result_without_host_dispatch() {
    let args = decision_args(json!("state"), ready_questions(), decision_options());
    let (first, journal) = run_with(
        DECISION_ARGS_BODY,
        args.clone(),
        &Arc::new(FakeHost::echo()),
    );
    let replay_host = Arc::new(FakeHost {
        decision_error: Some(HostError::Failed(MUST_NOT_CALL.into())),
        ..FakeHost::echo()
    });
    assert_eq!(
        resume(DECISION_ARGS_BODY, args, journal, &replay_host),
        first
    );
    assert!(replay_host.decisions().is_empty());
}

#[test_case(json!("state"), ready_questions(), json!({ "model": "changed", "timeout_ms": DECISION_TIMEOUT_MS }); "model")]
#[test_case(json!("state"), ready_questions(), json!({ "model": DECISION_MODEL, "timeout_ms": DECISION_TIMEOUT_MS + 1 }); "timeout")]
#[test_case(json!("changed"), ready_questions(), decision_options(); "state")]
#[test_case(json!("state"), json!([{ "type": "predicate", "name": "changed", "instructions": "Different?" }]), decision_options(); "questions")]
fn changed_decision_request_refuses_replay(state: Value, questions: Value, options: Value) {
    let (_, journal) = run_with(
        DECISION_ARGS_BODY,
        decision_args(json!("state"), ready_questions(), decision_options()),
        &Arc::new(FakeHost::echo()),
    );
    let replay_host = Arc::new(FakeHost::echo());
    let message = failure_message(resume(
        DECISION_ARGS_BODY,
        decision_args(state, questions, options),
        journal,
        &replay_host,
    ));
    assert!(message.contains(DIVERGENCE), "{message}");
    assert!(replay_host.decisions().is_empty());
}

#[test_case(&["ready"] => "decide: ready"; "one_id")]
#[test_case(&["ready", "risk", "route"] => "decide: ready, risk, route"; "three_ids")]
#[test_case(&["a1", "b2", "c3", "d4", "e5"] => "decide: a1, b2, c3 +2 more"; "five_ids")]
#[test_case(&[LONG_QUESTION_ID, "ready", SECRET_QUESTION_ID] => "decide: …, ready, …"; "free_text_ids_are_elided")]
fn decide_labels_name_the_first_question_ids(ids: &[&str]) -> String {
    let host = Arc::new(FakeHost::echo());
    let questions: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "type": "predicate", "name": id, "instructions": "Ready?" }))
        .collect();
    let (outcome, _) = run_with(
        DECISION_ARGS_BODY,
        decision_args(json!("state"), json!(questions), Value::Null),
        &host,
    );
    assert!(
        matches!(outcome, WorkflowOutcome::Completed(_)),
        "{outcome:?}"
    );
    let [label] = host
        .recorded()
        .labels
        .clone()
        .try_into()
        .expect("one decision call");
    label
}

#[test]
fn decisions_share_keys_and_host_calls_but_not_agent_budget() {
    let body = format!(
        r#"await decide(args, {READY});
        await agent("one");
        await decide(args, {READY});
        return budget().issued;"#
    );
    let host = Arc::new(FakeHost::echo());
    let (outcome, journal) = run_with(&body, json!("state"), &host);
    assert_eq!(outcome, WorkflowOutcome::Completed(json!(1)));
    assert_eq!(
        journal
            .entries()
            .map(|(call, entry)| (key_of(call), entry.name.clone()))
            .collect::<Vec<_>>(),
        [
            (CallKey(1), "decide".to_owned()),
            (CallKey(2), "agent".to_owned()),
            (CallKey(3), "decide".to_owned()),
        ]
    );
    let limits = EngineLimits {
        max_host_calls: FEW_HOST_CALLS,
        ..EngineLimits::default()
    };
    let limited_host = Arc::new(FakeHost::echo());
    let program = limited(&body, &FEW_HOST_CALLS_IMAGE, limits);
    let (outcome, _) = attempt(
        &program,
        json!("state"),
        None,
        &limited_host,
        TEST_AGENT_BUDGET,
    );
    let message = failure_message(outcome);
    assert!(message.contains(HOST_CALL_LIMIT), "{message}");
    assert_eq!(limited_host.decisions().len(), 1);
}

#[test]
fn decision_host_failures_are_catchable() {
    let host = Arc::new(FakeHost {
        decision_error: Some(HostError::Failed(MUST_NOT_CALL.into())),
        ..FakeHost::echo()
    });
    let body =
        format!("try {{ await decide(args, {READY}); }} catch (error) {{ return error.message; }}");
    let message = caught_message(run(&body, &host));
    assert!(message.contains(MUST_NOT_CALL), "{message}");
}

#[test]
fn rerank_orders_best_first_and_keeps_ties_in_input_order() {
    let host = Arc::new(FakeHost::echo());
    let candidates = [WORST, BEST, WORST, BEST, MIDDLE];
    assert_eq!(
        run_with(RERANK_BODY, rerank_args(&candidates, Value::Null), &host).0,
        WorkflowOutcome::Completed(json!([
            { "index": 1, "score": 0.9 },
            { "index": 3, "score": 0.9 },
            { "index": 4, "score": 0.5 },
            { "index": 0, "score": 0.2 },
            { "index": 2, "score": 0.2 },
        ]))
    );
    let decisions = host.decisions();
    assert_eq!(decisions.len(), 1);
    let (key, request) = &decisions[0];
    assert_eq!(*key, CallKey::FIRST);
    assert_eq!(request.state, json!({ "query": RERANK_QUERY }));
    assert_eq!(question_ids(request), ["c00", "c01", "c02", "c03", "c04"]);
    assert_eq!(
        request.questions["c01"],
        json!({
            "type": "noul",
            "instructions": { "statement": RERANK_STATEMENT, "candidate": BEST },
            "criteria": { "true": RERANK_RELEVANT, "false": RERANK_IRRELEVANT },
        })
    );
    assert_eq!((request.model.as_deref(), request.timeout_ms), (None, None));
}

#[test_case(MAX_RERANK_BATCH, &[MAX_RERANK_BATCH]; "one_full_batch")]
#[test_case(MAX_RERANK_BATCH + 1, &[MAX_RERANK_BATCH, 1]; "spills_into_a_second_batch")]
#[test_case(2 * MAX_RERANK_BATCH + 1, &[MAX_RERANK_BATCH, MAX_RERANK_BATCH, 1]; "three_batches")]
fn rerank_sends_one_keyed_decision_per_batch(count: usize, batches: &[usize]) {
    let host = Arc::new(FakeHost::echo());
    assert_eq!(
        run_with(
            RERANK_INDICES_BODY,
            rerank_args(&spilled_candidates(count), Value::Null),
            &host
        )
        .0,
        WorkflowOutcome::Completed(json!(spilled_ranking(count)))
    );
    let expected: Vec<(CallKey, Vec<String>)> = batches
        .iter()
        .enumerate()
        .map(|(batch, size)| {
            (
                CallKey::FIRST.offset(batch as u64).expect("key fits"),
                (0..*size).map(candidate_id).collect(),
            )
        })
        .collect();
    assert_eq!(
        host.decisions()
            .iter()
            .map(|(key, request)| (*key, question_ids(request)))
            .collect::<Vec<_>>(),
        expected
    );
}

#[test_case(1 => vec!["rerank: 1 candidate"]; "one_candidate")]
#[test_case(5 => vec!["rerank: 5 candidates"]; "one_batch")]
#[test_case(MAX_RERANK_BATCH + 1 => vec![
    "rerank: 65 candidates · batch 1 of 2",
    "rerank: 65 candidates · batch 2 of 2",
]; "two_batches")]
fn rerank_labels_count_candidates_and_batches(count: usize) -> Vec<String> {
    let host = Arc::new(FakeHost::echo());
    assert_eq!(
        run_with(
            RERANK_INDICES_BODY,
            rerank_args(&spilled_candidates(count), Value::Null),
            &host
        )
        .0,
        WorkflowOutcome::Completed(json!(spilled_ranking(count)))
    );
    host.recorded().labels.clone()
}

#[test_case(json!({}), &[1, 3, 2, 0]; "no_filters")]
#[test_case(json!({ "threshold": 0.5 }), &[1, 3, 2]; "threshold_keeps_equal_scores")]
#[test_case(json!({ "threshold": 1 }), &[]; "integer_threshold")]
#[test_case(json!({ "top_k": 2 }), &[1, 3]; "top_k")]
#[test_case(json!({ "threshold": 0.6, "top_k": 5 }), &[1, 3]; "top_k_beyond_the_survivors")]
#[test_case(json!({ "threshold": 0.1, "top_k": 1 }), &[1]; "threshold_then_top_k")]
fn rerank_applies_threshold_then_top_k(options: Value, expected: &[usize]) {
    let host = Arc::new(FakeHost::echo());
    assert_eq!(
        run_with(
            RERANK_INDICES_BODY,
            rerank_args(&[WORST, BEST, MIDDLE, BEST], options),
            &host
        )
        .0,
        WorkflowOutcome::Completed(json!(expected))
    );
    assert_eq!(host.decisions().len(), 1);
}

#[test]
fn rerank_replays_batches_and_keeps_filters_out_of_the_request() {
    let count = MAX_RERANK_BATCH + 1;
    let candidates = spilled_candidates(count);
    let options = |filter: Value| {
        let mut options = decision_options();
        options
            .as_object_mut()
            .expect("an object")
            .extend(filter.as_object().expect("an object").clone());
        options
    };
    let host = Arc::new(FakeHost::echo());
    let (outcome, journal) = run_with(
        RERANK_INDICES_BODY,
        rerank_args(&candidates, options(json!({ "threshold": 0.5 }))),
        &host,
    );
    assert_eq!(
        outcome,
        WorkflowOutcome::Completed(json!(spilled_ranking(count)))
    );
    assert!(host.decisions().iter().all(|(_, request)| {
        request.model.as_deref() == Some(DECISION_MODEL)
            && request.timeout_ms == Some(DECISION_TIMEOUT_MS)
    }));
    let replay_host = Arc::new(FakeHost {
        decision_error: Some(HostError::Failed(MUST_NOT_CALL.into())),
        ..FakeHost::echo()
    });
    assert_eq!(
        resume(
            RERANK_INDICES_BODY,
            rerank_args(&candidates, options(json!({ "top_k": 1 }))),
            journal,
            &replay_host
        ),
        WorkflowOutcome::Completed(json!([count - 1]))
    );
    assert!(replay_host.decisions().is_empty());
}

#[test]
fn a_partial_rerank_resumes_with_only_the_unsettled_batch() {
    let count = MAX_RERANK_BATCH + 1;
    let args = rerank_args(&spilled_candidates(count), Value::Null);
    let abandoned = Arc::new(FakeHost {
        abandon_after: Some(1),
        ..FakeHost::echo()
    });
    let (outcome, journal) = run_with(RERANK_INDICES_BODY, args.clone(), &abandoned);
    assert_eq!(outcome, WorkflowOutcome::Cancelled);
    assert_eq!(abandoned.decisions().len(), 2);
    let resumed = Arc::new(FakeHost::echo());
    assert_eq!(
        resume(RERANK_INDICES_BODY, args, journal, &resumed),
        WorkflowOutcome::Completed(json!(spilled_ranking(count)))
    );
    assert_eq!(
        resumed
            .decisions()
            .iter()
            .map(|(key, request)| (*key, question_ids(request)))
            .collect::<Vec<_>>(),
        [(CallKey(2), vec![candidate_id(0)])]
    );
}

#[test_case(r#"rerank(1 as any, ["a"])"#, RERANK_QUERY_TYPE; "query_type")]
#[test_case(r#"rerank(" ", ["a"])"#, RERANK_QUERY_TYPE; "query_blank")]
#[test_case(r#"rerank("q", "a" as any)"#, RERANK_CANDIDATES_TYPE; "candidates_type")]
#[test_case(r#"rerank("q", ["a", 1] as any)"#, RERANK_CANDIDATES_TYPE; "candidate_number")]
#[test_case(r#"rerank("q", [["a"]] as any)"#, RERANK_CANDIDATES_TYPE; "candidate_array")]
#[test_case(r#"rerank("q", ["a"], { unexpected: true } as any)"#, UNKNOWN_RERANK_OPTION; "unknown_option")]
#[test_case(r#"rerank("q", ["a"], { model: 1 } as any)"#, "model"; "model_type")]
#[test_case(r#"rerank("q", ["a"], { model: " " })"#, "model"; "model_blank")]
#[test_case(r#"rerank("q", ["a"], { timeout_ms: 0 })"#, "timeout_ms"; "timeout_zero")]
#[test_case(r#"rerank("q", ["a"], { timeout_ms: 1.5 })"#, "timeout_ms"; "timeout_float")]
#[test_case(r#"rerank("q", ["a"], { threshold: -0.1 })"#, RERANK_THRESHOLD_RANGE; "threshold_negative")]
#[test_case(r#"rerank("q", ["a"], { threshold: 1.5 })"#, RERANK_THRESHOLD_RANGE; "threshold_above_one")]
#[test_case(r#"rerank("q", ["a"], { threshold: "0.5" } as any)"#, RERANK_THRESHOLD_RANGE; "threshold_string")]
#[test_case(r#"rerank("q", ["a"], { top_k: 0 })"#, RERANK_TOP_K_TYPE; "top_k_zero")]
#[test_case(r#"rerank("q", ["a"], { top_k: 1.5 })"#, RERANK_TOP_K_TYPE; "top_k_float")]
#[test_case(r#"rerank("q", [], { top_k: -1 })"#, RERANK_TOP_K_TYPE; "options_checked_without_candidates")]
fn invalid_rerank_calls_are_catchable_without_host_call(call: &str, needle: &str) {
    let host = Arc::new(FakeHost::echo());
    let body = format!("try {{ await {call}; }} catch (error) {{ return error.message; }}");
    let message = caught_message(run(&body, &host));
    assert!(message.contains(needle), "{message}");
    assert!(host.decisions().is_empty());
}

#[test_case(r#"rerank("q", [])"#; "positional")]
#[test_case(r#"rerank("q", [], { threshold: 0.5, top_k: 1 })"#; "with_options")]
fn empty_candidates_rank_nothing_without_host_call(call: &str) {
    let host = Arc::new(FakeHost::echo());
    assert_eq!(
        run(&format!("return await {call};"), &host),
        WorkflowOutcome::Completed(json!([]))
    );
    assert!(host.decisions().is_empty());
}

#[test]
fn object_candidates_reach_the_host_as_data() {
    let host = Arc::new(FakeHost::echo());
    let body = format!(
        r#"return (await rerank("{RERANK_QUERY}", [{{ path: "{CANDIDATE_PATH}", line: {CANDIDATE_LINE} }}, "{BEST}"])).map((entry) => entry.index);"#
    );
    assert_eq!(run(&body, &host), WorkflowOutcome::Completed(json!([1, 0])));
    assert_eq!(
        host.decisions()[0].1.questions["c00"]["instructions"]["candidate"],
        json!({ "path": CANDIDATE_PATH, "line": CANDIDATE_LINE })
    );
}

#[test_case(HostError::Failed(MUST_NOT_CALL.into()) => WorkflowOutcome::Completed(json!(CAUGHT)); "failure_is_catchable")]
#[test_case(HostError::Cancelled => WorkflowOutcome::Cancelled; "cancelled")]
#[test_case(HostError::BudgetExhausted => WorkflowOutcome::BudgetLimited; "budget")]
fn rerank_host_errors_behave_as_decide_errors(error: HostError) -> WorkflowOutcome {
    let host = Arc::new(FakeHost {
        decision_error: Some(error),
        ..FakeHost::echo()
    });
    run(
        &format!(
            r#"try {{ await rerank("{RERANK_QUERY}", ["{BEST}"]); }} catch (error) {{ return "{CAUGHT}"; }}"#
        ),
        &host,
    )
}

#[test]
fn an_answer_outside_the_probability_range_is_catchable() {
    let body = format!(
        r#"try {{ await rerank("{RERANK_QUERY}", ["{BEST}", "{OUT_OF_RANGE}"]); }} catch (error) {{ return error.message; }}"#
    );
    let message = caught_message(run(&body, &Arc::new(FakeHost::echo())));
    assert!(
        message.contains(&format!("{RERANK_ANSWER_MISSING} 1")),
        "{message}"
    );
}

#[test]
fn the_poll_budget_fails_an_infinite_loop() {
    let limits = EngineLimits {
        polls: LOW_POLLS,
        ..EngineLimits::default()
    };
    let program = limited("while (true) {}", &LOW_POLLS_IMAGE, limits);
    let (outcome, _) = attempt(
        &program,
        Value::Null,
        None,
        &Arc::new(FakeHost::echo()),
        TEST_AGENT_BUDGET,
    );
    let message = failure_message(outcome);
    assert!(message.contains(COMPUTE_BUDGET), "{message}");
}

#[test]
fn the_guest_time_limit_fails_a_long_computation() {
    let limits = EngineLimits {
        guest_time: SHORT_GUEST_TIME,
        ..EngineLimits::default()
    };
    let program = limited("while (true) {}", &SHORT_GUEST_TIME_IMAGE, limits);
    let (outcome, _) = attempt(
        &program,
        Value::Null,
        None,
        &Arc::new(FakeHost::echo()),
        TEST_AGENT_BUDGET,
    );
    let message = failure_message(outcome);
    assert!(message.contains(COMPUTED_TOO_LONG), "{message}");
}

#[test]
fn a_cancellation_stops_a_compute_loop() {
    let host = Arc::new(FakeHost {
        cancel_on_start: true,
        ..FakeHost::echo()
    });
    let body = format!(
        r#"await agent("p");
        try {{ while (true) {{}} }} catch (error) {{ await agent("{AFTER_CATCH}"); }}"#
    );
    assert_eq!(run(&body, &host), WorkflowOutcome::Cancelled);
    assert!(
        host.prompts()
            .iter()
            .all(|(_, prompt)| prompt != AFTER_CATCH),
        "{HOST_AFTER_TERMINAL}"
    );
}

#[test]
fn the_host_call_limit_fails_the_run() {
    let limits = EngineLimits {
        max_host_calls: FEW_HOST_CALLS,
        ..EngineLimits::default()
    };
    let program = limited(
        r#"await agent("a"); await agent("b"); await agent("c");"#,
        &FEW_HOST_CALLS_IMAGE,
        limits,
    );
    let (outcome, _) = attempt(
        &program,
        Value::Null,
        None,
        &Arc::new(FakeHost::echo()),
        TEST_AGENT_BUDGET,
    );
    let message = failure_message(outcome);
    assert!(message.contains(HOST_CALL_LIMIT), "{message}");
}

#[test]
fn the_output_limit_fails_the_result() {
    let limits = EngineLimits {
        max_output_bytes: SMALL_OUTPUT_BYTES,
        ..EngineLimits::default()
    };
    let program = limited(r#"return "this is far too long";"#, &IMAGE, limits);
    let (outcome, _) = attempt(
        &program,
        Value::Null,
        None,
        &Arc::new(FakeHost::echo()),
        TEST_AGENT_BUDGET,
    );
    let message = failure_message(outcome);
    assert!(message.contains(RESULT_TOO_LARGE), "{message}");
}

#[test]
fn the_log_limit_fails_the_run_even_when_caught() {
    let limits = EngineLimits {
        max_log_entries: FEW_LOG_ENTRIES,
        ..EngineLimits::default()
    };
    let program = limited(
        r#"try { for (;;) { log("again"); } } catch (error) { return "caught"; }"#,
        &IMAGE,
        limits,
    );
    let (outcome, _) = attempt(
        &program,
        Value::Null,
        None,
        &Arc::new(FakeHost::echo()),
        TEST_AGENT_BUDGET,
    );
    let message = failure_message(outcome);
    assert!(message.contains(LOG_LIMIT), "{message}");
}

#[test_case(r#"try { pause("user", "wait"); } catch (error) { return "caught"; }"#; "direct")]
#[test_case(r#"try { [1].map(() => pause("user", "wait")); } catch (error) { return "caught"; }"#; "in_a_callback")]
#[test_case(r#"try { await Promise.resolve().then(() => pause("user", "wait")); } catch (error) { return "caught"; }"#; "in_a_promise_reaction")]
fn pause_ends_the_attempt_even_when_caught(body: &str) {
    assert_eq!(
        run(body, &Arc::new(FakeHost::echo())),
        WorkflowOutcome::Paused {
            kind: PauseKind::new("user").expect("valid kind"),
            message: "wait".into(),
        }
    );
}

#[test]
fn an_invalid_pause_kind_is_catchable() {
    let outcome = run(
        r#"try { pause("", "wait"); } catch (error) { return "caught"; }"#,
        &Arc::new(FakeHost::echo()),
    );
    assert_eq!(outcome, WorkflowOutcome::Completed(json!(CAUGHT)));
}

#[test]
fn falling_off_the_end_completes_with_null() {
    assert_eq!(
        run("const x = 1;", &Arc::new(FakeHost::echo())),
        WorkflowOutcome::Completed(Value::Null)
    );
}

#[test]
fn null_args_read_as_null() {
    let (outcome, _) = run_with(
        r#"return args === null ? "null" : "object";"#,
        Value::Null,
        &Arc::new(FakeHost::echo()),
    );
    assert_eq!(outcome, WorkflowOutcome::Completed(json!("null")));
}

#[test]
fn an_uncaught_error_fails_the_run_with_its_message() {
    let message = failure_message(run(
        r#"const result = await agent("go"); return result.output.missing.deeper;"#,
        &Arc::new(FakeHost::echo()),
    ));
    assert!(message.contains("deeper"), "{message}");
}

#[test_case(r#"agent("p", { bogus: 1 } as any)"#, "bogus"; "unknown_option")]
#[test_case(r#"agent("p", { label: 1 } as any)"#, "label"; "non_string_option")]
#[test_case(r#"agent("p", { capability_mode: "nonsense" } as any)"#, "nonsense"; "unknown_mode")]
#[test_case(r#"agent("p", { output_schema: "x" } as any)"#, "output_schema"; "schema_not_an_object")]
#[test_case(r#"agent("p", { prompt: "q" } as any)"#, "prompt"; "prompt_conflict")]
#[test_case(r#"agent("   ")"#, "prompt"; "blank_prompt")]
#[test_case(r#"agent(1 as any)"#, "prompt"; "prompt_not_a_string")]
fn option_errors_are_script_visible(call: &str, needle: &str) {
    let host = Arc::new(FakeHost::echo());
    let message = caught_message(run(
        &format!(
            "try {{ await {call}; }} catch (error) {{ return error.message; }}\nreturn \"unreached\";"
        ),
        &host,
    ));
    assert!(message.contains(needle), "{message}");
    assert!(host.requests().is_empty());
    assert_eq!(budget_after(call), 0, "{BUDGET_COUNTS_ISSUED}");
}

/// What `budget().issued` reads after `call` was refused.
fn budget_after(call: &str) -> u64 {
    let outcome = run(
        &format!("try {{ await {call}; }} catch {{}}\nreturn budget().issued;"),
        &Arc::new(FakeHost::echo()),
    );
    match outcome {
        WorkflowOutcome::Completed(issued) => issued.as_u64().expect("a count"),
        other => panic!("expected Completed, got {other:?}"),
    }
}

#[test]
fn agent_options_reach_the_host() {
    let host = Arc::new(FakeHost::echo());
    let outcome = run(
        r#"const result = await agent("do it", {
            label: "worker", capability_mode: "execute", phase: "P", profile: "fast",
            model_job: "best", output_schema: { type: "object" },
        });
        return result.output;"#,
        &host,
    );
    assert_eq!(outcome, WorkflowOutcome::Completed(json!("do it")));
    assert_eq!(
        host.requests(),
        [(
            CallKey::FIRST,
            AgentRequest {
                prompt: "do it".into(),
                label: Some("worker".into()),
                capability_mode: CapabilityMode::Build,
                output_schema: Some(json!({ "type": "object" })),
                phase: Some("P".into()),
                profile: Some("fast".into()),
                model_job: Some(ModelJob::Best),
            }
        )]
    );
}

#[test]
fn a_script_error_fails_at_its_place_in_the_script() {
    let outcome = run(
        "const ready = true;\nthrow new Error(\"boom\");",
        &Arc::new(FakeHost::echo()),
    );
    assert_eq!(
        failure_message(outcome),
        format!("Error: boom {}", placed(3, THROWN_COLUMN))
    );
}

#[test]
fn a_failed_call_fails_where_the_script_made_it() {
    let host = Arc::new(FakeHost::failing(HostError::Failed("boom".into())));
    let outcome = run(
        "const ready = true;\nconst found = await agent(`p ${[1].join()}`,\n  {});",
        &host,
    );
    let message = failure_message(outcome);
    assert!(message.ends_with(&placed(3, AGENT_COLUMN)), "{message}");
}

#[test]
fn host_failure_is_catchable() {
    let host = Arc::new(FakeHost::failing(HostError::Failed("boom".into())));
    let outcome = run(
        r#"try { await agent("p"); } catch (error) { return `caught: ${error.message}`; }"#,
        &host,
    );
    assert_eq!(
        outcome,
        WorkflowOutcome::Completed(json!("caught: host failure: boom"))
    );
}

#[test_case(HostError::Cancelled => WorkflowOutcome::Cancelled; "cancelled")]
#[test_case(HostError::BudgetExhausted => WorkflowOutcome::BudgetLimited; "budget")]
fn terminal_host_errors_are_uncatchable(error: HostError) -> WorkflowOutcome {
    let host = Arc::new(FakeHost::failing(error));
    let outcome = run(
        &format!(
            r#"try {{ await Promise.all([1, 2].map(() => agent("p"))); }} catch (error) {{ await agent("{AFTER_CATCH}"); return "{CAUGHT}"; }}"#
        ),
        &host,
    );
    assert!(
        host.prompts()
            .iter()
            .all(|(_, prompt)| prompt != AFTER_CATCH),
        "{HOST_AFTER_TERMINAL}"
    );
    outcome
}

#[test]
fn a_journaled_run_replays_without_host_calls() {
    let first = Arc::new(FakeHost::echo());
    let expected = WorkflowOutcome::Completed(json!(["one", "two", "three", "/scratch/r.md"]));
    let (outcome, journal) = run_with(JOURNALED_BODY, json!({ "objective": "test" }), &first);
    assert_eq!(outcome, expected);
    assert_eq!(
        journal
            .entries()
            .map(|(call, _)| key_of(call))
            .collect::<Vec<_>>(),
        [CallKey(1), CallKey(2), CallKey(3), CallKey(4)]
    );
    assert_eq!(first.emissions(), ["phase:A", "log:x"]);

    let replay = Arc::new(FakeHost::failing(HostError::Failed(MUST_NOT_CALL.into())));
    assert_eq!(
        resume(
            JOURNALED_BODY,
            json!({ "objective": "test" }),
            journal,
            &replay
        ),
        expected
    );
    assert!(replay.requests().is_empty());
    assert!(replay.scratch().is_empty());
    assert!(replay.emissions().is_empty());
}

#[test]
fn promise_all_keeps_input_order_and_starts_one_batch() {
    let host = Arc::new(FakeHost::echo());
    assert_eq!(
        run(FAN_OUT_BODY, &host),
        WorkflowOutcome::Completed(json!(["first", "a", "b", "c", "agent-#2"]))
    );
    assert_eq!(
        host.recorded().batches.clone(),
        [vec![CallKey(1)], vec![CallKey(2), CallKey(3), CallKey(4)]],
        "{ONE_BATCH}"
    );
    assert_eq!(
        host.prompts(),
        [
            (CallKey(1), "first".to_owned()),
            (CallKey(2), "a".to_owned()),
            (CallKey(3), "b".to_owned()),
            (CallKey(4), "c".to_owned()),
        ]
    );
}

#[test]
fn a_resume_after_an_abandoned_attempt_redispatches_only_the_calls_in_flight() {
    let abandoned = Arc::new(FakeHost {
        abandon_after: Some(2),
        ..FakeHost::echo()
    });
    let (outcome, journal) = run_with(FAN_OUT_BODY, Value::Null, &abandoned);
    assert_eq!(outcome, WorkflowOutcome::Cancelled);
    assert_eq!(issued_calls(&journal), [CallKey(2), CallKey(3)]);

    let resumed = Arc::new(FakeHost::echo());
    assert_eq!(
        resume(FAN_OUT_BODY, Value::Null, journal, &resumed),
        WorkflowOutcome::Completed(json!(["first", "a", "b", "c", "agent-#2"]))
    );
    assert_eq!(
        resumed.prompts(),
        [(CallKey(2), "a".to_owned()), (CallKey(3), "b".to_owned())],
        "{NO_DUPLICATE_AGENTS}"
    );
    assert_eq!(
        resumed.recorded().batches.clone(),
        [vec![CallKey(2), CallKey(3)]]
    );
}

#[test]
fn a_budget_limited_attempt_resumes_the_refused_batch() {
    let limited_host = Arc::new(FakeHost::failing(HostError::BudgetExhausted));
    let (outcome, journal) = run_with(FAN_OUT_BODY, Value::Null, &limited_host);
    assert_eq!(outcome, WorkflowOutcome::BudgetLimited);
    assert_eq!(issued_calls(&journal), [CallKey(1)]);

    let resumed = Arc::new(FakeHost::echo());
    assert!(matches!(
        resume(FAN_OUT_BODY, Value::Null, journal, &resumed),
        WorkflowOutcome::Completed(_)
    ));
    assert_eq!(resumed.prompts().len(), 4);
}

/// Fails the agent named [`FLAKY`] and echoes every other.
fn flaky_host() -> FakeHost {
    FakeHost::new(Box::new(|key, request| match request.prompt.as_str() {
        FLAKY => Err(HostError::Failed(FLAKY.into())),
        prompt => Ok(agent_result(format!("agent-{key}"), true, json!(prompt))),
    }))
}

#[test]
fn an_uncaught_failure_leaves_its_call_to_run_again() {
    let body = format!(r#"await agent("first"); return (await agent("{FLAKY}")).output;"#);
    let (outcome, journal) = run_with(&body, Value::Null, &Arc::new(flaky_host()));
    let message = failure_message(outcome);
    assert!(message.contains(FLAKY), "{message}");
    assert_eq!(issued_calls(&journal), [CallKey(2)], "{FAILURE_RETRIED}");

    let resumed = Arc::new(FakeHost::echo());
    assert_eq!(
        resume(&body, Value::Null, journal, &resumed),
        WorkflowOutcome::Completed(json!(FLAKY))
    );
    assert_eq!(
        resumed.prompts(),
        [(CallKey(2), FLAKY.to_owned())],
        "{FAILURE_RETRIED}"
    );
}

#[test]
fn a_caught_failure_is_journaled_once_the_script_moves_on() {
    let body = format!(
        r#"let note = "ok";
        try {{ await agent("{FLAKY}"); }} catch (error) {{ note = error.message; }}
        await agent("after");
        return note;"#
    );
    let (_, journal) = run_with(
        &body,
        Value::Null,
        &Arc::new(FakeHost {
            abandon_after: Some(1),
            ..flaky_host()
        }),
    );
    assert_eq!(
        issued_calls(&journal),
        [CallKey(2)],
        "{CAUGHT_FAILURE_KEPT}"
    );

    let resumed = Arc::new(FakeHost::echo());
    assert_eq!(
        resume(&body, Value::Null, journal, &resumed),
        WorkflowOutcome::Completed(json!(format!("host failure: {FLAKY}")))
    );
    assert_eq!(
        resumed.prompts(),
        [(CallKey(2), "after".to_owned())],
        "{CAUGHT_FAILURE_KEPT}"
    );
}

#[test]
fn budget_counts_every_agent_the_script_asked_for() {
    assert_eq!(
        run(BUDGET_BODY, &Arc::new(FakeHost::echo())),
        WorkflowOutcome::Completed(json!([3, TEST_AGENT_BUDGET, TEST_AGENT_BUDGET - 3])),
        "{BUDGET_COUNTS_ISSUED}"
    );
}

/// The threshold sits between what the script has really spent and what a replay that counted
/// only freshly dispatched agents would report, so that replay would take the other branch.
#[test]
fn a_budget_branch_takes_the_same_path_on_a_replay() {
    let expected = WorkflowOutcome::Completed(json!(false));
    let (outcome, journal) = run_with(BUDGET_BRANCH_BODY, Value::Null, &Arc::new(FakeHost::echo()));
    assert_eq!(outcome, expected);

    let replay = Arc::new(FakeHost::failing(HostError::Failed(MUST_NOT_CALL.into())));
    assert_eq!(
        resume(BUDGET_BRANCH_BODY, Value::Null, journal, &replay),
        expected,
        "{BUDGET_SURVIVES_REPLAY}"
    );
    assert!(replay.requests().is_empty(), "{BUDGET_SURVIVES_REPLAY}");
}

/// The first attempt's host refuses the pair the budget cannot hold. The resume raises the
/// budget: `issued` still counts the three agents the script asked for, replayed or not, and
/// only the refused pair runs.
#[test]
fn a_resume_with_a_raised_budget_counts_what_the_script_issued() {
    const FIRST_BUDGET: u32 = 1;
    const RAISED_BUDGET: u32 = 3;
    let program = program(&script(BUDGET_BODY));
    let limited = Arc::new(FakeHost::new(Box::new(|key, request| match key {
        CallKey::FIRST => Ok(agent_result(
            format!("agent-{key}"),
            true,
            json!(request.prompt),
        )),
        _ => Err(HostError::BudgetExhausted),
    })));
    let (outcome, journal) = attempt(&program, Value::Null, None, &limited, FIRST_BUDGET);
    assert_eq!(outcome, WorkflowOutcome::BudgetLimited);

    let resumed = Arc::new(FakeHost::echo());
    let (outcome, _) = attempt(
        &program,
        Value::Null,
        Some(journal),
        &resumed,
        RAISED_BUDGET,
    );
    assert_eq!(
        outcome,
        WorkflowOutcome::Completed(json!([3, RAISED_BUDGET, 0])),
        "{BUDGET_SURVIVES_REPLAY}"
    );
    assert_eq!(
        resumed.prompts(),
        [(CallKey(2), "a".to_owned()), (CallKey(3), "b".to_owned())],
        "{NO_DUPLICATE_AGENTS}"
    );
}

#[test]
fn changed_arguments_diverge_from_the_journal() {
    let body = "await agent(args.prompt); return null;";
    let (_, journal) = run_with(
        body,
        json!({ "prompt": "one" }),
        &Arc::new(FakeHost::echo()),
    );
    let message = failure_message(resume(
        body,
        json!({ "prompt": "two" }),
        journal,
        &Arc::new(FakeHost::echo()),
    ));
    assert!(message.contains(DIVERGENCE), "{message}");
}

#[test]
fn emissions_are_suppressed_while_replaying() {
    let body = r#"phase("A"); const x = await agent("one"); log("x"); const y = await agent("two");
        log("after"); return x.output + y.output;"#;
    let first = Arc::new(FakeHost::echo());
    let (outcome, journal) = run_with(body, Value::Null, &first);
    assert_eq!(outcome, WorkflowOutcome::Completed(json!("onetwo")));
    assert_eq!(first.emissions(), ["phase:A", "log:x", "log:after"]);

    let replay = Arc::new(FakeHost::echo());
    assert_eq!(
        resume(body, Value::Null, journal, &replay),
        WorkflowOutcome::Completed(json!("onetwo"))
    );
    assert_eq!(replay.emissions(), ["log:after"]);
    assert!(replay.requests().is_empty());
}

fn finding(label: &str, index: usize, severity: &str) -> Value {
    json!({
        "path": format!("src/{label}.rs"),
        "line": index.to_string(),
        "claim": format!("{label} defect {index}"),
        "evidence": format!("{label} evidence {index}"),
        "consequence": format!("{label} breaks {index}"),
        "severity": severity,
    })
}

/// The JSON a prompt carries between `open` and `close`.
fn packet(prompt: &str, open: &str, close: &str) -> Vec<Value> {
    let start = prompt.find(open).expect("packet open") + open.len();
    let end = prompt.find(close).expect("packet close");
    serde_json::from_str(&prompt[start..end]).expect("packet json")
}

/// Refuters answer from the packet they were handed, so the bijection check passes and the
/// script reaches the ranking and report it guards.
fn review_changes_host(refute_everything: bool) -> FakeHost {
    FakeHost::new(Box::new(move |key, request| {
        let label = request.label.clone().unwrap_or_default();
        let output = if label == SURVEYOR {
            json!({
                "readable": true,
                "summary": CHANGE_SUMMARY,
                "files": [{ "path": "src/a.rs", "change": "rewrote it", "risk": "high" }],
            })
        } else if let Some(dimension) = label.strip_prefix(REVIEWER_PREFIX) {
            let severity = if dimension == SECURITY_DIMENSION {
                BLOCKER_SEVERITY
            } else {
                "minor"
            };
            json!({ "findings": [finding(dimension, 1, severity)] })
        } else if label.starts_with(REFUTER_PREFIX) {
            let verdicts: Vec<Value> = packet(&request.prompt, FINDINGS_OPEN, FINDINGS_CLOSE)
                .iter()
                .map(|found| {
                    let refuted = refute_everything || found["dimension"] == "performance";
                    json!({
                        "finding_id": found["id"],
                        "verdict": if refuted { "refuted" } else { "upheld" },
                        "reason": "read the code",
                    })
                })
                .collect();
            json!({ "verdicts": verdicts })
        } else if label == REVIEW_WRITER {
            Value::String(REVIEW_BODY.into())
        } else {
            return Err(HostError::Failed(format!("unexpected label {label}")));
        };
        Ok(agent_result(format!("agent-{key}"), true, output))
    }))
}

fn completed_builtin(
    source: &str,
    args: Value,
    host: FakeHost,
    agent_budget: u32,
) -> (Value, Arc<FakeHost>) {
    let host = Arc::new(host);
    match attempt(&program(source), args, None, &host, agent_budget).0 {
        WorkflowOutcome::Completed(value) => (value, host),
        other => panic!("expected Completed, got {other:?}"),
    }
}

fn run_review_changes(host: FakeHost, agent_budget: u32) -> (Value, Arc<FakeHost>) {
    completed_builtin(
        REVIEW_CHANGES_SOURCE,
        json!({ "scope": "the working tree" }),
        host,
        agent_budget,
    )
}

#[test]
fn review_changes_drops_refuted_findings_and_ranks_the_rest() {
    let (result, host) = run_review_changes(review_changes_host(false), TEST_AGENT_BUDGET);
    assert_eq!(result["status"], "reviewed", "{result}");
    let findings = result["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), DIMENSION_COUNT - 1, "{result}");
    assert_eq!(
        findings[0]["severity"], BLOCKER_SEVERITY,
        "{RANKED_BY_SEVERITY}"
    );
    assert!(
        findings
            .iter()
            .all(|found| found["dimension"] != "performance"),
        "{REFUTED_ARE_DROPPED}"
    );
    assert_eq!(
        host.phases(),
        ["Survey", "Review", "Refute", "Report"],
        "{result}"
    );
    assert!(
        result["report"]
            .as_str()
            .expect("report")
            .contains(REVIEW_BODY)
    );
}

#[test]
fn review_changes_reports_nothing_when_every_finding_is_refuted() {
    let (result, host) = run_review_changes(review_changes_host(true), TEST_AGENT_BUDGET);
    assert_eq!(result["findings"], json!([]), "{result}");
    assert_eq!(host.phases(), ["Survey", "Review", "Refute", "Report"]);
    assert_eq!(host.scratch().len(), 1);
}

/// Every reviewer is an agent the user pays for, and every one of them would have reviewed the
/// same nothing. The report has to say so too: a run that read no change is the one most likely
/// to be mistaken for a clean one.
#[test]
fn review_changes_stops_when_the_survey_could_read_nothing() {
    let surveyor_only = FakeHost::new(Box::new(|key, request| {
        let label = request.label.clone().unwrap_or_default();
        if label != SURVEYOR {
            return Err(HostError::Failed(format!("unexpected label {label}")));
        }
        let output = json!({ "readable": false, "summary": UNREADABLE_SUMMARY, "files": [] });
        Ok(agent_result(format!("agent-{key}"), true, output))
    }));
    let (result, host) = run_review_changes(surveyor_only, TEST_AGENT_BUDGET);
    assert_eq!(result["status"], UNREVIEWED_STATUS, "{result}");
    assert_eq!(
        host.phases(),
        ["Survey"],
        "{NOTHING_READ_DISPATCHES_NOBODY}"
    );
    let report = result["report"].as_str().expect("report");
    assert!(
        report.contains(UNREADABLE_SUMMARY) && !report.contains(CLEAN_VERDICT),
        "{NOTHING_READ_IS_NOT_A_PASS}"
    );
}

/// A run with no room left for refuters must still deliver a review, and must say the findings
/// in it went unchallenged.
#[test]
fn review_changes_skips_refutation_when_the_budget_is_nearly_spent() {
    let (result, host) = run_review_changes(review_changes_host(false), DIMENSION_COUNT as u32 + 2);
    assert_eq!(result["status"], "partial", "{result}");
    assert_eq!(
        result["findings"].as_array().map(Vec::len),
        Some(DIMENSION_COUNT),
        "{UNCHALLENGED_ARE_KEPT}"
    );
    assert_eq!(host.phases(), ["Survey", "Review", "Refute", "Report"]);
    let report = result["report"].as_str().expect("report");
    assert!(
        report.contains(UNCHALLENGED_NOTE),
        "{UNCHALLENGED_ARE_KEPT}"
    );
    assert!(
        report.contains(PARTIAL_VERDICT_MARKER),
        "{PARTIAL_IS_SAID_UP_FRONT}"
    );
}

/// Five reviewers that all failed found nothing because none of them ever looked. Calling that
/// "no findings" reports a clean bill of health for a change nobody read.
#[test]
fn review_changes_does_not_call_a_degraded_run_clean() {
    let reviewers_fail = FakeHost::new(Box::new(|key, request| {
        if request.label.as_deref() != Some(SURVEYOR) {
            return Ok(agent_result(format!("agent-{key}"), false, Value::Null));
        }
        let output = json!({
            "readable": true,
            "summary": CHANGE_SUMMARY,
            "files": [{ "path": "src/a.rs", "change": "rewrote it", "risk": "high" }],
        });
        Ok(agent_result(format!("agent-{key}"), true, output))
    }));
    let (result, _) = run_review_changes(reviewers_fail, TEST_AGENT_BUDGET);
    assert_eq!(result["status"], "partial", "{result}");
    let report = result["report"].as_str().expect("report");
    assert!(
        !report.contains(CLEAN_VERDICT),
        "{NOTHING_READ_IS_NOT_A_PASS}"
    );
    assert!(report.contains(GAPS_VERDICT), "{report}");
}

/// Every refuter rules the `the-boundary` cause out and every other cause in, so the survivors
/// separate on how many refuters upheld them.
fn root_cause_host() -> FakeHost {
    FakeHost::new(Box::new(move |key, request| {
        let label = request.label.clone().unwrap_or_default();
        let output = if let Some(strand) = label.strip_prefix(EVIDENCE_PREFIX) {
            json!({
                "observations": [{
                    "fact": format!("{strand} fact"),
                    "locator": format!("src/{strand}.rs:1"),
                    "relevance": "direct",
                }],
                "gaps": [],
            })
        } else if let Some(stance) = label.strip_prefix(HYPOTHESIS_PREFIX) {
            json!({
                "hypotheses": [{
                    "cause": format!("{stance} cause"),
                    "mechanism": format!("{stance} mechanism"),
                    "supporting_ids": ["observation-0"],
                    "disconfirming": format!("check {stance}"),
                }],
            })
        } else if label.starts_with(REFUTER_PREFIX) {
            let verdicts: Vec<Value> = packet(&request.prompt, CAUSES_OPEN, CAUSES_CLOSE)
                .iter()
                .map(|cause| {
                    let refuted = cause["stance"] == REFUTED_STANCE;
                    json!({
                        "cause_id": cause["id"],
                        "verdict": if refuted { "refuted" } else { "survives" },
                        "reason": "read the code",
                    })
                })
                .collect();
            json!({ "verdicts": verdicts })
        } else if label == DIAGNOSIS_WRITER {
            Value::String(DIAGNOSIS_BODY.into())
        } else {
            return Err(HostError::Failed(format!("unexpected label {label}")));
        };
        Ok(agent_result(format!("agent-{key}"), true, output))
    }))
}

fn run_root_cause(agent_budget: u32) -> (Value, Arc<FakeHost>) {
    completed_builtin(
        ROOT_CAUSE_SOURCE,
        json!({ "failure": "it panics on startup" }),
        root_cause_host(),
        agent_budget,
    )
}

#[test]
fn root_cause_rules_out_the_refuted_stance_and_ranks_by_convergence() {
    let (result, host) = run_root_cause(TEST_AGENT_BUDGET);
    assert_eq!(result["status"], "diagnosed", "{result}");
    let causes = result["causes"].as_array().expect("causes");
    assert_eq!(causes.len(), STANCE_COUNT - 1, "{result}");
    assert!(
        causes.iter().all(|cause| cause["stance"] != REFUTED_STANCE),
        "{REFUTED_STANCE_IS_DROPPED}"
    );
    assert_eq!(
        causes[0]["upheld_by"], STANCE_COUNT,
        "{RANKED_BY_CONVERGENCE}"
    );
    assert_eq!(
        host.phases(),
        ["Evidence", "Hypothesize", "Refute", "Report"]
    );
    assert!(
        result["report"]
            .as_str()
            .expect("report")
            .contains(DIAGNOSIS_BODY)
    );
}

/// With room for the writer but not for a refuter, the causes still reach a report and the
/// report says nothing challenged them.
#[test]
fn root_cause_reports_unchallenged_causes_when_the_budget_runs_out() {
    let (result, _) = run_root_cause((STRAND_COUNT + STANCE_COUNT) as u32 + 1);
    assert_eq!(result["status"], "partial", "{result}");
    assert_eq!(
        result["causes"].as_array().map(Vec::len),
        Some(STANCE_COUNT),
        "{UNREFUTED_ARE_KEPT}"
    );
    let report = result["report"].as_str().expect("report");
    assert!(report.contains(UNREFUTED_NOTE), "{UNREFUTED_ARE_KEPT}");
    assert!(
        report.contains(PARTIAL_EVIDENCE_MARKER),
        "{PARTIAL_IS_SAID_UP_FRONT}"
    );
}

fn claim(label: &str, index: usize) -> Value {
    json!({
        "claim": format!("{label} claim {index}"),
        "evidence": format!("{label} evidence {index}"),
        "source_title": format!("{label} source {index}"),
        "source_locator": format!("https://example.org/{label}/{index}"),
        "source_type": "primary",
        "confidence": "high",
    })
}

fn deep_research_host(researchers_fail: bool) -> FakeHost {
    FakeHost::new(Box::new(move |key, request| {
        let label = request.label.clone().unwrap_or_default();
        let output = if label == PLANNER {
            json!({ "questions": ["What is A?", "What is B?"] })
        } else if label.starts_with(RESEARCHER_PREFIX) {
            if researchers_fail {
                return Ok(agent_result(format!("agent-{key}"), false, Value::Null));
            }
            json!({ "claims": [claim(&label, 1), claim(&label, 2)], "uncertainties": [] })
        } else if label.starts_with(VERIFIER_PREFIX) {
            let verdicts: Vec<Value> = packet(&request.prompt, PACKET_OPEN, PACKET_CLOSE)
                .iter()
                .map(|claim| {
                    json!({
                        "claim_id": claim["id"],
                        "supported": true,
                        "reason": "checked",
                        "evidence": "independent evidence",
                        "source_title": "Independent source",
                        "source_locator": "https://example.org/check",
                    })
                })
                .collect();
            json!({ "verdicts": verdicts })
        } else if label == SYNTHESIZER {
            Value::String(REPORT_BODY.into())
        } else {
            return Err(HostError::Failed(format!("unexpected label {label}")));
        };
        Ok(agent_result(format!("agent-{key}"), true, output))
    }))
}

fn run_deep_research(researchers_fail: bool) -> (Value, Arc<FakeHost>) {
    completed_builtin(
        DEEP_RESEARCH_SOURCE,
        json!({ "query": "test" }),
        deep_research_host(researchers_fail),
        TEST_AGENT_BUDGET,
    )
}

#[test]
fn deep_research_verifies_claims_end_to_end() {
    let (result, host) = run_deep_research(false);
    assert_eq!(result["status"], "verified", "{result}");
    assert_eq!(
        result["verified_claim_ids"].as_array().map(Vec::len),
        Some(4)
    );
    assert_eq!(host.phases(), ["Plan", "Research", "Verify", "Report"]);
    let scratch = host.scratch();
    assert_eq!(scratch.len(), 1);
    assert_eq!(scratch[0].0, REPORT_FILE);
    assert!(scratch[0].1.contains(SOURCES_HEADING));
    assert_eq!(result["path"], format!("{SCRATCH_ROOT}/{REPORT_FILE}"));
}

#[test]
fn deep_research_reports_partial_when_researchers_fail() {
    let (result, host) = run_deep_research(true);
    assert_eq!(result["status"], "partial", "{result}");
    assert_eq!(result["verified_claim_ids"], json!([]));
    assert_eq!(host.phases(), ["Plan", "Research"]);
    assert_eq!(host.scratch().len(), 1);
}
