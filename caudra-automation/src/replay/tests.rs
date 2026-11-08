use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use serde_json::json;
use test_case::test_case;
use workcell_js_runtime::{CallId, Ending, Entry, JournalSink, Settlement};

use super::*;
use crate::args::resolve;
use crate::engine::{ErrorKind, FiringEnd, FiringError, FiringLimits, StopKind};
use crate::event::{EventDetail, SessionStatus, SessionView, WorkView};
use crate::host::{FailureKind, HttpMethod, HttpRequest, HttpTarget, MAX_HTTP_TIMEOUT};
use crate::limits::LimitReason;
use crate::untrusted::Untrusted;

const HEADER: &str = concat!(
    r#"export const meta = { name: "replayed", description: "Runs a journaled firing again", "#,
    r#"triggers: [{ kind: "schedule", every: "10m" }], network: ["https://api.example.com"], "#,
    r#"messaging: { send: ["@peer-*"], publish: ["swarm.status", "broadcast"] }, "#,
    r#"workflows: ["review-changes"] };"#,
    "\n",
);
const SEED: u64 = 11;
const NOW_MS: i64 = 1_791_189_000_000;
const AT: i64 = 1_791_189_000;
const FIRE_ID: &str = "fire-1";
const SESSION_ID: &str = "session-1";
const MODE: &str = "build";
const TITLE: &str = "CI watcher";
const API_URL: &str = "https://api.example.com/v1/runs";
const OK_STATUS: u16 = 200;
const UNAVAILABLE_STATUS: u16 = 503;
const RESPONSE_BODY: &str = r#"{"state":"failure"}"#;
const VERDICT: &str = "failure";
const TIMED_OUT: &str = "the request timed out after 30s";
const GOAL: &str = "The build passes";
const LIMITED_UNTIL: i64 = NOW_MS + 60_000;
const GET_RUNS: &str = r#"http({ method: "GET", url: "https://api.example.com/v1/runs" })"#;
const GET_JOBS: &str = r#"http({ method: "GET", url: "https://api.example.com/v1/jobs" })"#;
const MUST_CHECK: &str = "the script type-checks";
const MUST_RESOLVE: &str = "the args resolve";
const MUST_RESTORE: &str = "the recorded journal restores";
const MUST_COMMIT: &str = "the dry run would commit a change";
const EXPECTED_STOP: &str = "expected a stopped dry run";

/// Keeps what a live firing journals, so a test can replay it.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Recorded>>);

#[derive(Default)]
struct Recorded {
    issued: Vec<(CallId, Entry)>,
    settled: BTreeMap<CallId, Settlement>,
}

impl JournalSink for Recorder {
    type Error = Infallible;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), Infallible> {
        self.0
            .lock()
            .expect(MUST_RESTORE)
            .issued
            .extend_from_slice(calls);
        Ok(())
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), Infallible> {
        self.0
            .lock()
            .expect(MUST_RESTORE)
            .settled
            .insert(call, settlement.clone());
        Ok(())
    }

    fn finish(&mut self, _: &Ending) -> Result<(), Infallible> {
        Ok(())
    }
}

/// Answers `http` with each of `answers` in turn and records nothing else.
struct Live {
    answers: Mutex<Vec<Result<HttpResponse, Failure>>>,
}

impl AutomationHost for Live {
    fn now_ms(&self) -> i64 {
        NOW_MS
    }

    fn git_compare(&self, _base: &str) -> Result<Option<GitCompare>, Failure> {
        Ok(None)
    }

    fn interrupted(&self) -> Option<Interruption> {
        None
    }

    fn admit(&self) -> Result<(), LimitRefusal> {
        Ok(())
    }

    fn act(&self, _site: CallSite, request: ActionRequest) -> HostResult<ActionReply> {
        match request {
            ActionRequest::Http(_) => self
                .answers
                .lock()
                .expect(MUST_RESTORE)
                .remove(0)
                .map(ActionReply::Http)
                .map_err(HostError::Failure),
            _ => Ok(ActionReply::Done),
        }
    }
}

fn get(url: &str) -> ActionRequest {
    ActionRequest::Http(HttpRequest {
        method: HttpMethod::Get,
        target: HttpTarget::Url(url.to_owned()),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        bearer_env: None,
        secret_headers: BTreeMap::new(),
        payload: None,
        timeout: MAX_HTTP_TIMEOUT,
    })
}

fn response(status: u16) -> HttpResponse {
    HttpResponse {
        status,
        body: RESPONSE_BODY.to_owned(),
        json: Some(json!({ "state": VERDICT })),
    }
}

fn refusal() -> LimitRefusal {
    LimitRefusal {
        reason: LimitReason::Cooldown,
        until: LIMITED_UNTIL,
    }
}

fn scheduled() -> Event {
    Event {
        fire_id: FIRE_ID.to_owned(),
        at: AT,
        session: SessionView {
            id: SESSION_ID.to_owned(),
            title: Untrusted::text(TITLE),
            name: None,
            mode: MODE.to_owned(),
            status: SessionStatus::Idle,
            status_since: AT,
            goal: None,
            autopilot: None,
            cost: None,
            groups: Vec::new(),
            work: WorkView::default(),
        },
        detail: EventDetail::Schedule {
            scheduled_for: AT,
            late_by_s: 0,
        },
    }
}

fn program(body: &str, limits: &FiringLimits) -> Program {
    smol::block_on(Program::check_with(
        &format!("{HEADER}{body}"),
        limits.clone(),
    ))
    .expect(MUST_CHECK)
}

/// Fires `body` live against `answers` and returns the journal it kept.
fn recorded(body: &str, answers: Vec<Result<HttpResponse, Failure>>) -> Journal {
    fired(body, answers).0
}

fn fired(body: &str, answers: Vec<Result<HttpResponse, Failure>>) -> (Journal, FiringOutcome) {
    let program = program(body, &FiringLimits::default());
    let args = resolve(&program.meta().args, &Value::Null).expect(MUST_RESOLVE);
    let start = program.start_record(SEED, u64::try_from(NOW_MS).expect(MUST_RESTORE));
    let recorder = Recorder::default();
    let outcome = run_firing(
        Firing {
            program: &program,
            event: &scheduled(),
            state: &json!({}),
            args: &args,
            host: &Live {
                answers: Mutex::new(answers),
            },
        },
        Journal::new(start.clone()),
        recorder.clone(),
    );
    let mut recorded = recorder.0.lock().expect(MUST_RESTORE);
    let settled = std::mem::take(&mut recorded.settled);
    let entries = recorded.issued.drain(..).map(|(call, mut entry)| {
        if let Some(settlement) = settled.get(&call) {
            entry.state = CallState::Settled(settlement.clone());
        }
        (call, entry)
    });
    (
        Journal::restore(start, entries).expect(MUST_RESTORE),
        outcome,
    )
}

fn replay(
    body: &str,
    journal: &[JournalEntry],
    admission: Result<(), LimitRefusal>,
    limits: &FiringLimits,
) -> DryRunReport {
    let program = program(body, limits);
    let args = resolve(&program.meta().args, &Value::Null).expect(MUST_RESOLVE);
    dry_run(DryRun {
        program: &program,
        event: &scheduled(),
        state: &json!({}),
        args: &args,
        seed: SEED,
        now_ms: NOW_MS,
        journal,
        admission,
    })
}

fn replayed(body: &str, journal: &[JournalEntry]) -> DryRunReport {
    replay(body, journal, Ok(()), &FiringLimits::default())
}

fn answers(report: &DryRunReport) -> Vec<(ActionRequest, Answer)> {
    report
        .actions
        .iter()
        .map(|action| (action.request.clone(), action.answer))
        .collect()
}

fn committed(report: DryRunReport) -> Value {
    report.outcome.state.expect(MUST_COMMIT).state
}

#[test]
fn http_answers_from_the_recorded_firing_journal() {
    let body = format!(
        "const response = await {GET_RUNS}; state.status = response.status; state.verdict = response.json?.get(\"state\") ?? null;"
    );
    let journal = journal_entries(&recorded(&body, vec![Ok(response(OK_STATUS))]));
    let report = replayed(&body, &journal);
    assert_eq!(answers(&report), vec![(get(API_URL), Answer::Journal)]);
    assert_eq!(
        committed(report),
        json!({ "status": OK_STATUS, "verdict": { UNTRUSTED_TAG: VERDICT } })
    );
}

#[test]
fn a_request_the_journal_does_not_hold_is_stubbed() {
    let journal = journal_entries(&recorded(
        &format!("await {GET_JOBS};"),
        vec![Ok(response(OK_STATUS))],
    ));
    let report = replayed(
        &format!(
            "const response = await {GET_RUNS}; state.status = response.status; state.body = response.body; state.parsed = response.json !== null;"
        ),
        &journal,
    );
    assert_eq!(answers(&report), vec![(get(API_URL), Answer::Stubbed)]);
    assert_eq!(
        committed(report),
        json!({ "status": STUB_STATUS, "body": { UNTRUSTED_TAG: "" }, "parsed": false })
    );
}

#[test]
fn each_journal_entry_answers_one_request_in_order() {
    let twice = format!("await {GET_RUNS}; await {GET_RUNS};");
    let journal = journal_entries(&recorded(
        &twice,
        vec![Ok(response(OK_STATUS)), Ok(response(UNAVAILABLE_STATUS))],
    ));
    let report = replayed(
        &format!(
            "state.statuses = [(await {GET_RUNS}).status, (await {GET_RUNS}).status, (await {GET_RUNS}).status];"
        ),
        &journal,
    );
    assert_eq!(
        answers(&report),
        vec![
            (get(API_URL), Answer::Journal),
            (get(API_URL), Answer::Journal),
            (get(API_URL), Answer::Stubbed),
        ]
    );
    assert_eq!(
        committed(report),
        json!({ "statuses": [OK_STATUS, UNAVAILABLE_STATUS, STUB_STATUS] })
    );
}

#[test]
fn a_journaled_failure_is_thrown_again() {
    let body = format!(
        "try {{ await {GET_RUNS}; }} catch (error) {{ state.kind = (error as AutomationError).kind; }}"
    );
    let journal = journal_entries(&recorded(
        &body,
        vec![Err(Failure::new(FailureKind::Timeout, TIMED_OUT))],
    ));
    let report = replayed(&body, &journal);
    assert_eq!(answers(&report), vec![(get(API_URL), Answer::Journal)]);
    assert_eq!(
        committed(report),
        json!({ "kind": FailureKind::Timeout.as_str() })
    );
}

#[test]
fn a_dry_run_is_deterministic_and_matches_the_firing_it_replays() {
    let body = format!(
        "const response = await {GET_RUNS}; state.token = `${{response.body}}`.length; state.random = Math.random(); state.at = Date.now();"
    );
    let (journal, live) = fired(&body, vec![Ok(response(OK_STATUS))]);
    let journal = journal_entries(&journal);
    let first = replayed(&body, &journal);
    assert_eq!(first, replayed(&body, &journal));
    assert_eq!(first.outcome.state, live.state);
}

#[test]
fn effects_are_recorded_with_placeholder_replies() {
    let report = replayed(
        r#"await message("Fix the build");
        const goal = await set_goal("The build passes");
        const sent = await send("@peer-1", "hi");
        const published = await publish("swarm.status", "online");
        const broadcasted = await broadcast("online");
        const run = await start_workflow("review-changes", {});
        await notify("replayed");
        await pause_automations("enough");
        await log("done");
        state.ids = [goal.condition, sent.message_id, published.message_id, broadcasted.audience, run.run_id];
        done("enough");"#,
        &[],
    );
    assert_eq!(
        report
            .actions
            .iter()
            .map(|action| (action.request.kind(), action.answer))
            .collect::<Vec<_>>(),
        [
            ActionKind::Message,
            ActionKind::SetGoal,
            ActionKind::Send,
            ActionKind::Publish,
            ActionKind::Broadcast,
            ActionKind::StartWorkflow,
            ActionKind::Notify,
            ActionKind::Pause,
            ActionKind::Log,
            ActionKind::Done,
        ]
        .map(|kind| (kind, Answer::Recorded))
    );
    assert_eq!(
        committed(report),
        json!({ "ids": [GOAL, DRY_MESSAGE_ID, DRY_MESSAGE_ID, Audience::Broadcast, DRY_RUN_ID] })
    );
}

#[test]
fn now_answers_the_original_firing_time() {
    let report = replayed("state.unix = now().unix;", &[]);
    assert_eq!(committed(report), json!({ "unix": AT }));
}

#[test_case(Err(refusal()), r#"await notify("replayed");"# => Some(refusal()); "a_limit_on_an_acting_firing")]
#[test_case(Err(refusal()), r#"await log("replayed");"# => None; "a_limit_on_a_firing_that_does_not_act")]
#[test_case(Err(refusal()), r#"done("replayed");"# => None; "done_while_limited")]
#[test_case(Ok(()), r#"await notify("replayed");"# => None; "no_limit")]
fn automation_limits_are_reported_not_enforced(
    admission: Result<(), LimitRefusal>,
    body: &str,
) -> Option<LimitRefusal> {
    let report = replay(body, &[], admission, &FiringLimits::default());
    assert_eq!(report.outcome.end, FiringEnd::Completed);
    assert_eq!(report.actions.len(), 1);
    report.limited
}

#[test_case(FiringLimits::default(), r#"await send("@stranger", "hi");"# => (StopKind::Capability, 0); "capabilities")]
#[test_case(FiringLimits { max_actions: 1, ..FiringLimits::default() }, r#"await notify("one"); await notify("two");"# => (StopKind::FiringLimit, 1); "per_firing_limits")]
fn policy_still_applies(limits: FiringLimits, body: &str) -> (StopKind, usize) {
    let report = replay(body, &[], Ok(()), &limits);
    let FiringEnd::Stopped(FiringError {
        kind: ErrorKind::Stop(kind),
        ..
    }) = report.outcome.end
    else {
        panic!("{EXPECTED_STOP}: {:?}", report.outcome.end);
    };
    (kind, report.actions.len())
}
