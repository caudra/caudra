use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use caudra_browser::BrowserError;
use caudra_browser::agent::{AgentCall, AgentError, AgentReply};
use caudra_browser::codrive::{RunControl, RunEvent, RunStep};
use caudra_browser::hold::Held;
use caudra_browser::marks::{Image, PNG};
use caudra_browser::observe::{Challenge, Crop, Op};
use caudra_config::browser::BrowserDriver;
use caudra_config::decisions::{
    DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
};
use caudra_config::spaces::SpaceContext;
use caudra_decision::{
    Answer, Capabilities, ChoiceAnswer, DecisionEngine, DecisionError, DecisionRequest,
    DecisionResponse, NoulAnswer, QuestionType, Usage,
};
use caudra_storage::StateDir;
use serde_json::{Value, json};
use smol::channel::{self, Sender};
use smol::future;
use test_case::test_case;

use super::super::tests::{GOAL, PAGE_URL, TAB, element, observation};
use super::super::{Driver, Mode, NO_ENGINE, RunSpec, resolve};
use super::*;
use crate::engine_run::choice::MALFORMED;
use crate::engine_run::{
    Clock, Compose, Composed, GIVEN, MAX_INPUTS, NOT_WAITING_FOR_TEXT, UNKNOWN_RUN, too_many_inputs,
};
use crate::tools::native::browser::{Answer as Reply, BrowserReach};

#[cfg(target_os = "linux")]
mod chromium;

const EMAIL_KEY: &str = "email";
const EMAIL: &str = "ada@example.com";
const THANKS: &str = "Thanks for subscribing";
const SURE: f64 = 0.95;
const ENDPOINT: &str = "http://127.0.0.1:9/v1";
const MARKS_DATA: &str = "iVBORw0K";
const FIRST_CANDIDATE: &str = "c1";
const STEER: &str = "use the work address";
const SESSION: &str = "s1";
const ELSEWHERE: &str = "https://elsewhere.example/";
const OTHER_PAGE: &str = "k2";
const HOLD: &str = "hld_1";
/// The id the first run toward [`GOAL`] in a process goes by.
const GOAL_RUN: &str = "brn_sign-up-newsletter";

/// A signup form: an email field and a button, and a thank-you page once it is sent.
#[derive(Default)]
struct Form {
    email: Option<String>,
    sent: bool,
    password: bool,
    /// Performs to refuse as stale before taking any.
    stale: usize,
    performs: Vec<(Op, Option<String>)>,
    /// The page shows a human check.
    challenge: bool,
    /// Observations that show the run paused before the user resumes it; `usize::MAX` for
    /// a pause that never ends.
    paused: usize,
    /// Steps the user let through the pause.
    steps: usize,
    /// Performs the user's pause holds back, though the observation before showed none.
    hold: usize,
    /// What the user steered the run with, which the next observation carries.
    steer: Vec<String>,
    /// What the driver told the tab of its run.
    events: Vec<RunEvent>,
    /// The run each observation named.
    observers: Vec<Option<String>>,
    /// The page key observations show in place of the usual one.
    page_key: Option<String>,
    /// The page key an observation with crops shows.
    crop_page_key: Option<String>,
    /// Observations after which the page is on another origin.
    away_after: Option<usize>,
    /// The origins each observation may read frames of.
    origins: Vec<Option<Vec<String>>>,
    /// Told when a perform comes, which then never answers.
    block: Option<Sender<()>>,
    /// The user took the tab over, so observations are refused.
    taken: bool,
    /// The user took the tab over before the run started on it.
    taken_before_start: bool,
    /// Why observations are refused otherwise.
    refusal: Option<String>,
    /// The tab and reason of each handoff the driver asked for.
    handoffs: Vec<(Option<String>, String)>,
    /// The session each call named.
    sessions: Vec<Option<String>>,
}

impl Form {
    fn control(&mut self) -> RunControl {
        let control = RunControl {
            paused: self.paused > 0,
            step: self.steps > 0,
            steer: std::mem::take(&mut self.steer),
        };
        self.paused = self
            .paused
            .saturating_sub(usize::from(self.paused != usize::MAX));
        control
    }
}

#[derive(Default)]
struct Page(Mutex<Form>);

impl Page {
    fn with(form: Form) -> Arc<Self> {
        Arc::new(Self(Mutex::new(form)))
    }

    fn reply(&self, call: AgentCall) -> Result<Value, AgentError> {
        let mut form = self.0.lock().unwrap();
        form.sessions.push(call.session);
        match call.request {
            AgentRequest::Observe {
                marks,
                crops,
                run,
                origins,
                ..
            } => {
                form.origins.push(origins);
                if form.taken {
                    return Err(AgentError::Held(Held {
                        tab: TAB.to_owned(),
                        hold: HOLD.to_owned(),
                    }));
                }
                if let Some(refusal) = &form.refusal {
                    return Err(refusal.clone().into());
                }
                let mut page = observation();
                if form
                    .away_after
                    .is_some_and(|after| form.observers.len() >= after)
                {
                    page.url = ELSEWHERE.to_owned();
                }
                form.observers.push(run);
                page.run = Some(form.control());
                if let Some(key) = &form.page_key {
                    page.page_key = key.clone();
                }
                if let Some(key) = form.crop_page_key.as_ref().filter(|_| !crops.is_empty()) {
                    page.page_key = key.clone();
                }
                page.challenge = form.challenge.then_some(Challenge::Captcha);
                match form.sent {
                    true => page.text = THANKS.to_owned(),
                    false => {
                        let mut email = element("e1", "textbox", "Email", &[Op::Type, Op::Press]);
                        email.value = form.email.clone();
                        page.elements =
                            vec![email, element("e2", "button", "Subscribe", &[Op::Click])];
                        if form.password {
                            let mut password = element("e3", "textbox", "Password", &[Op::Type]);
                            password.sensitive = true;
                            page.elements.push(password);
                        }
                    }
                }
                let image = Image {
                    mime: PNG.to_owned(),
                    width: 1,
                    height: 1,
                    data: MARKS_DATA.to_owned(),
                };
                page.marks = marks.then(|| image.clone());
                page.crops = crops
                    .into_iter()
                    .map(|element| Crop {
                        element,
                        image: image.clone(),
                    })
                    .collect();
                Ok(json!(page))
            }
            AgentRequest::Perform {
                op, element, value, ..
            } => {
                if form.stale > 0 {
                    form.stale -= 1;
                    return Err(STALE_ELEMENT.into());
                }
                if form.hold > 0 {
                    form.hold -= 1;
                    return Err(RUN_PAUSED.into());
                }
                if form.paused > 0 {
                    if form.steps == 0 {
                        return Err(RUN_PAUSED.into());
                    }
                    form.steps -= 1;
                }
                form.performs.push((op, value.clone()));
                match (op, element.as_deref()) {
                    (Op::Type, Some("e1")) => form.email = value,
                    (Op::Click, Some("e2")) => form.sent = true,
                    _ => {}
                }
                Ok(json!({ "tab": TAB }))
            }
            AgentRequest::Drive { event, .. } => {
                if form.taken_before_start && matches!(event, RunEvent::Start { .. }) {
                    return Err(AgentError::Held(Held {
                        tab: TAB.to_owned(),
                        hold: HOLD.to_owned(),
                    }));
                }
                form.events.push(event);
                Ok(json!({ "tab": TAB }))
            }
            AgentRequest::Handoff { tab, reason } => {
                form.handoffs.push((tab, reason));
                Ok(json!({ "tab": TAB, "hold": HOLD, "state": "waiting", "untrusted": true }))
            }
            other => Err(format!("unexpected {other:?}").into()),
        }
    }
}

impl BrowserReach for Page {
    fn call(&self, call: AgentCall) -> Reply {
        if let AgentRequest::Perform { .. } = call.request
            && let Some(block) = &self.0.lock().unwrap().block
        {
            block.try_send(()).unwrap();
            return Box::pin(future::pending());
        }
        let reply = AgentReply::from(self.reply(call));
        Box::pin(async move { reply })
    }

    fn unavailable(&self) -> Option<String> {
        None
    }
}

type Answers = dyn Fn(&DecisionRequest) -> Result<DecisionResponse, DecisionError> + Send + Sync;

/// An engine that answers each request as `answers` says and keeps every request.
struct Scripted {
    sees: bool,
    answers: Box<Answers>,
    requests: Arc<Mutex<Vec<DecisionRequest>>>,
}

#[async_trait]
impl DecisionEngine for Scripted {
    fn capabilities(&self) -> Capabilities {
        Capabilities { images: self.sees }
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        _deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError> {
        self.requests.lock().unwrap().push(request.clone());
        (self.answers)(request)
    }
}

/// Waits no time, and counts how long it was asked to.
#[derive(Default)]
struct Instantly(Mutex<Duration>);

#[async_trait]
impl Clock for Instantly {
    async fn sleep(&self, duration: Duration) {
        *self.0.lock().unwrap() += duration;
    }
}

/// Writes `text` for every field, and counts the calls.
#[derive(Default)]
struct Writer {
    text: Option<String>,
    calls: AtomicUsize,
}

#[async_trait]
impl Compose for Writer {
    async fn compose(&self, _prompt: &str) -> Result<Composed, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Composed {
            text: self.text.clone(),
            usd: None,
        })
    }
}

/// An answer to every question of `request`: each choice on what `picks` names at its
/// probability, the rest shared out, else on its first key; each predicate at `met`.
fn reply(request: &DecisionRequest, picks: &[(&str, &str, f64)], met: f64) -> DecisionResponse {
    let answers = request
        .questions
        .iter()
        .map(|(name, question)| {
            let answer = match question.kind {
                QuestionType::Noul => Answer::Noul(NoulAnswer { noul: met }),
                _ => {
                    let keys: Vec<&String> = question
                        .criteria
                        .as_ref()
                        .and_then(Value::as_object)
                        .map(|criteria| criteria.keys().collect())
                        .unwrap_or_default();
                    let (choice, p) = picks
                        .iter()
                        .find(|(question, _, _)| question == name)
                        .map_or((keys[0].as_str(), 1.0), |(_, choice, p)| (*choice, *p));
                    let rest = (1.0 - p) / (keys.len() - 1) as f64;
                    Answer::Choice(ChoiceAnswer {
                        choice: choice.to_owned(),
                        probabilities: keys
                            .iter()
                            .map(|key| ((*key).clone(), if *key == choice { p } else { rest }))
                            .collect(),
                        confidence: p,
                    })
                }
            };
            (name.clone(), answer)
        })
        .collect();
    DecisionResponse {
        model: request.model.clone(),
        answers,
        usage: Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
        cache_hit: false,
    }
}

fn state(request: &DecisionRequest) -> &str {
    request.state[STATE_FIELD].as_str().unwrap_or_default()
}

/// Fills the email from `value` (an input id or `compose`), then sends the form, at `p`.
fn filling(value: &'static str, p: f64) -> Box<Answers> {
    Box::new(move |request| {
        let page = state(request);
        let picks: &[(&str, &str, f64)] = if page.contains(THANKS) {
            &[(ask::OPERATION, ask::DONE, p)]
        } else if !page.contains("\"Email\" = ") {
            &[
                (ask::OPERATION, "type", p),
                ("type_target", "e1", p),
                (ask::TYPE_VALUE, value, p),
            ]
        } else {
            &[(ask::OPERATION, "click", p), ("click_target", "e2", p)]
        };
        let met = if page.contains(THANKS) { SURE } else { 0.0 };
        Ok(reply(request, picks, met))
    })
}

struct Harness {
    page: Arc<Page>,
    writer: Arc<Writer>,
    clock: Arc<Instantly>,
    requests: Arc<Mutex<Vec<DecisionRequest>>>,
    driver: Driver,
    _root: tempfile::TempDir,
}

fn harness(form: Form, sees: bool, answers: Box<Answers>, written: Option<&str>) -> Harness {
    let root = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let page = Page::with(form);
    let writer = Arc::new(Writer {
        text: written.map(str::to_owned),
        ..Writer::default()
    });
    let clock = Arc::new(Instantly::default());
    let driver = Driver {
        reach: Arc::clone(&page) as Arc<dyn BrowserReach>,
        directory: root.path().to_path_buf(),
        decisions: Some(decisions(
            root.path(),
            Scripted {
                sees,
                answers,
                requests: Arc::clone(&requests),
            },
        )),
        composer: Arc::clone(&writer) as Arc<dyn Compose>,
        progress: Box::new(|_| {}),
        configured: BrowserDriver::Auto,
        session: Some(SESSION.to_owned()),
        space: SpaceContext::detached(),
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
    };
    Harness {
        page,
        writer,
        clock,
        requests,
        driver,
        _root: root,
    }
}

fn decisions(root: &Path, engine: Scripted) -> Decisions {
    let mut config = DecisionsConfig {
        endpoint: Some(DecisionEndpoint::new(
            "test",
            DecisionProtocol::OpenAI,
            ENDPOINT.parse().unwrap(),
        )),
        log: false,
        features: DecisionFeatures::OFF,
        ..DecisionsConfig::default()
    };
    config.features.browser = FeatureMode::Enforce;
    Decisions::with_engine(config, &StateDir::from_path(root.into()), engine).unwrap()
}

fn spec(inputs: &[(&str, &str)]) -> RunSpec {
    RunSpec {
        goal: Some(GOAL.to_owned()),
        inputs: inputs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        ..RunSpec::default()
    }
}

fn ops(result: &Value) -> Vec<&str> {
    result["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["op"].as_str().unwrap())
        .collect()
}

fn run(harness: &Harness, spec: RunSpec, once: bool) -> Value {
    smol::block_on(harness.driver.call(spec, once)).unwrap()
}

#[test]
fn a_run_fills_the_form_from_its_inputs_and_confirms_the_goal() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(ops(&result), ["type", "click", "done"]);
    assert_eq!(result["steps"][0]["value"], "i1");
    assert_eq!(harness.page.0.lock().unwrap().email.as_deref(), Some(EMAIL));
    let requests = harness.requests.lock().unwrap();
    assert!(!requests[0].state.to_string().contains(EMAIL));
    assert_eq!(harness.writer.calls.load(Ordering::SeqCst), 0);
    let sessions = &harness.page.0.lock().unwrap().sessions;
    assert!(
        sessions
            .iter()
            .all(|session| session.as_deref() == Some(SESSION))
    );
}

#[test_case(0.95, 0.97, SURE, "stepped", 0 ; "sure_acts")]
#[test_case(0.7, 0.9, SURE, "stepped", 1 ; "middling_compares_candidates_then_acts")]
#[test_case(0.7, 0.9, 0.4, "needs", 1 ; "middling_with_no_sure_candidate_asks_for_guidance")]
#[test_case(0.5, 0.9, SURE, "needs", 0 ; "unsure_asks_for_guidance")]
fn confidence_routes_a_step(
    op_p: f64,
    target_p: f64,
    candidate_p: f64,
    status: &str,
    comparisons: usize,
) {
    let answers: Box<Answers> = Box::new(move |request| {
        Ok(match request.questions.contains_key(FIRST_CANDIDATE) {
            true => reply(request, &[], candidate_p),
            false => reply(
                request,
                &[
                    (ask::OPERATION, "click", op_p),
                    ("click_target", "e2", target_p),
                ],
                0.0,
            ),
        })
    });
    let form = Form {
        email: Some(EMAIL.to_owned()),
        ..Form::default()
    };
    let harness = harness(form, false, answers, None);

    let result = run(&harness, spec(&[]), true);

    assert_eq!(result["status"], status, "{result}");
    let compared = harness
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.questions.contains_key(FIRST_CANDIDATE))
        .count();
    assert_eq!(compared, comparisons);
    assert_eq!(harness.page.0.lock().unwrap().sent, status == "stepped");
}

#[test]
fn an_answer_that_does_not_hold_together_asks_for_guidance() {
    let answers: Box<Answers> = Box::new(|request| {
        let mut response = reply(request, &[(ask::OPERATION, "click", SURE)], 0.0);
        if let Some(Answer::Choice(answer)) = response.answers.get_mut(ask::OPERATION) {
            answer.choice = ask::BLOCKED.to_owned();
        }
        Ok(response)
    });
    let harness = harness(Form::default(), false, answers, None);

    let result = run(&harness, spec(&[]), false);

    assert_eq!(result["status"], "needs");
    assert_eq!(result["needs"], "guidance");
    assert_eq!(result["reason"], MALFORMED);
    assert!(harness.page.0.lock().unwrap().performs.is_empty());
}

#[test]
fn a_run_without_text_stops_for_it_and_resumes_with_it() {
    let harness = harness(Form::default(), false, filling(ask::COMPOSE, SURE), None);

    let stopped = run(&harness, spec(&[]), false);

    assert_eq!(stopped["status"], "needs", "{stopped}");
    assert_eq!(stopped["run"], GOAL_RUN);
    assert_eq!(stopped["needs"], "text");
    assert_eq!(stopped["field"]["element"], "e1");
    assert_eq!(harness.writer.calls.load(Ordering::SeqCst), 1);
    let resumed = run(
        &harness,
        RunSpec {
            resume: stopped["run"].as_str().map(str::to_owned),
            text: Some(EMAIL.to_owned()),
            ..RunSpec::default()
        },
        false,
    );
    assert_eq!(resumed["status"], "done", "{resumed}");
    assert_eq!(resumed["run"], stopped["run"]);
    assert_eq!(resumed["steps"][0]["value"], GIVEN);
    assert_eq!(harness.page.0.lock().unwrap().email.as_deref(), Some(EMAIL));
}

#[test]
fn the_side_model_writes_text_no_input_holds() {
    let harness = harness(
        Form::default(),
        false,
        filling(ask::COMPOSE, SURE),
        Some(EMAIL),
    );

    let result = run(&harness, spec(&[]), false);

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(result["steps"][0]["value"], COMPOSED);
    assert_eq!(result["cost"]["text_calls"], 1);
    assert_eq!(harness.page.0.lock().unwrap().email.as_deref(), Some(EMAIL));
}

#[test]
fn a_password_field_never_gets_written_text() {
    let answers: Box<Answers> = Box::new(|request| {
        Ok(reply(
            request,
            &[(ask::OPERATION, "type", SURE), ("type_target", "e3", SURE)],
            0.0,
        ))
    });
    let form = Form {
        password: true,
        ..Form::default()
    };
    let harness = harness(form, false, answers, Some(EMAIL));

    let result = run(&harness, spec(&[]), false);

    assert_eq!(result["needs"], "text", "{result}");
    assert_eq!(result["reason"], SENSITIVE_FIELD);
    assert_eq!(result["field"]["sensitive"], true);
    assert_eq!(harness.writer.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_run_stops_at_its_step_cap() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);
    let capped = RunSpec {
        max_steps: Some(1),
        ..spec(&[(EMAIL_KEY, EMAIL)])
    };

    let result = run(&harness, capped, false);

    assert_eq!(result["status"], "limit");
    assert_eq!(result["reason"], STEP_LIMIT);
    assert_eq!(ops(&result), ["type"]);
}

#[test]
fn an_endpoint_that_refuses_images_gets_text_only_for_the_rest_of_the_run() {
    let fill = filling("i1", SURE);
    let answers: Box<Answers> = Box::new(move |request| match request.images.is_empty() {
        true => fill(request),
        false => Err(DecisionError::Http {
            status: BAD_REQUEST,
            retry_after: None,
            detail: None,
        }),
    });
    let harness = harness(Form::default(), true, answers, None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "done", "{result}");
    let requests = harness.requests.lock().unwrap();
    assert_eq!(requests[0].images.len(), 1);
    assert!(
        requests[1..]
            .iter()
            .all(|request| request.images.is_empty())
    );
}

#[test]
fn a_stale_element_is_observed_again_and_retried() {
    let form = Form {
        stale: 1,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(ops(&result), ["type", "click", "done"]);
}

#[test]
fn a_page_that_stays_stale_ends_the_run() {
    let form = Form {
        stale: usize::MAX,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "blocked");
    assert_eq!(result["reason"], STALE_TOO_OFTEN);
}

#[test]
fn a_page_off_the_allowed_origins_ends_the_run() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);
    let fenced = RunSpec {
        allowed_origins: Some(vec!["https://other.example".to_owned()]),
        ..spec(&[(EMAIL_KEY, EMAIL)])
    };

    let result = run(&harness, fenced, false);

    assert_eq!(result["reason"], OUTSIDE_ORIGINS);
    assert!(harness.requests.lock().unwrap().is_empty());
}

/// The engine then never sees a frame of another origin, which the observation leaves out.
#[test]
fn a_runs_observations_read_only_frames_of_the_allowed_origins() {
    let allowed = Some(vec![PAGE_URL.to_owned()]);
    let harness = harness(Form::default(), false, filling("i1", SURE), None);
    let fenced = RunSpec {
        allowed_origins: allowed.clone(),
        ..spec(&[(EMAIL_KEY, EMAIL)])
    };

    let result = run(&harness, fenced, false);

    assert_eq!(result["status"], "done");
    let form = harness.page.0.lock().unwrap();
    assert!(!form.origins.is_empty());
    assert!(form.origins.iter().all(|origins| *origins == allowed));
}

#[test]
fn the_agent_driver_hands_back_the_page() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);
    let handed = RunSpec {
        driver: Some(BrowserDriver::Agent),
        ..spec(&[])
    };

    let result = run(&harness, handed, false);

    assert_eq!(result["status"], "agent");
    assert_eq!(result["observation"]["elements"][0]["id"], "e1");
    assert!(harness.requests.lock().unwrap().is_empty());
}

#[test_case(None, BrowserDriver::Auto, true, Ok("engine") ; "auto_with_an_endpoint")]
#[test_case(None, BrowserDriver::Auto, false, Ok("agent") ; "auto_without_one")]
#[test_case(Some(BrowserDriver::Agent), BrowserDriver::Decisions, true, Ok("agent") ; "the_call_wins")]
#[test_case(None, BrowserDriver::Decisions, false, Err(NO_ENGINE) ; "decisions_without_an_endpoint")]
fn the_driver_resolves_from_the_call_then_the_config(
    asked: Option<BrowserDriver>,
    configured: BrowserDriver,
    endpoint: bool,
    resolved: Result<&str, &str>,
) {
    let root = tempfile::tempdir().unwrap();
    let engine = endpoint.then(|| {
        decisions(
            root.path(),
            Scripted {
                sees: false,
                answers: filling("i1", SURE),
                requests: Arc::default(),
            },
        )
    });

    let mode = resolve(asked, configured, engine.as_ref()).map(|mode| match mode {
        Mode::Engine(_) => "engine",
        Mode::Agent => "agent",
    });

    assert_eq!(mode, resolved);
}

#[test]
fn text_for_a_run_that_waits_for_none_is_refused() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);
    let first = run(
        &harness,
        RunSpec {
            max_steps: Some(1),
            ..spec(&[(EMAIL_KEY, EMAIL)])
        },
        false,
    );

    let refused = smol::block_on(harness.driver.call(
        RunSpec {
            resume: first["run"].as_str().map(str::to_owned),
            text: Some(EMAIL.to_owned()),
            ..RunSpec::default()
        },
        false,
    ));

    assert_eq!(refused, Err(AgentError::from(NOT_WAITING_FOR_TEXT)));
}

#[test]
fn a_finished_run_cannot_be_resumed() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);
    let done = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    let refused = smol::block_on(harness.driver.call(
        RunSpec {
            resume: done["run"].as_str().map(str::to_owned),
            ..RunSpec::default()
        },
        false,
    ));

    assert_eq!(refused, Err(AgentError::from(UNKNOWN_RUN)));
}

fn events(harness: &Harness) -> Vec<RunEvent> {
    harness.page.0.lock().unwrap().events.clone()
}

/// Why the tab waits after the last end of a run, `Some(None)` when it waits for nothing.
fn ended(harness: &Harness) -> Option<Option<String>> {
    events(harness)
        .into_iter()
        .rev()
        .find_map(|event| match event {
            RunEvent::End { waiting, .. } => Some(waiting),
            _ => None,
        })
}

fn handoffs(harness: &Harness) -> Vec<(Option<String>, String)> {
    harness.page.0.lock().unwrap().handoffs.clone()
}

fn slept(harness: &Harness) -> Duration {
    *harness.clock.0.lock().unwrap()
}

fn shown_steps(harness: &Harness) -> Vec<RunStep> {
    events(harness)
        .into_iter()
        .filter_map(|event| match event {
            RunEvent::Step { step, .. } => Some(step),
            _ => None,
        })
        .collect()
}

#[test]
fn a_paused_run_waits_then_stops_for_the_user() {
    let form = Form {
        paused: usize::MAX,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "needs", "{result}");
    assert_eq!(result["needs"], "user");
    assert_eq!(result["reason"], PAUSED);
    assert_eq!(slept(&harness), HOLD_WAIT);
    assert!(harness.requests.lock().unwrap().is_empty());
    assert!(harness.page.0.lock().unwrap().performs.is_empty());
    assert_eq!(ended(&harness), Some(Some(PAUSED.to_owned())));
}

#[test]
fn a_run_goes_on_once_the_user_resumes_it() {
    let form = Form {
        paused: 2,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(slept(&harness), HOLD_POLL * 2);
    assert_eq!(ended(&harness), Some(None));
}

#[test]
fn a_step_the_user_lets_through_takes_one_action_and_pauses_again() {
    let form = Form {
        paused: usize::MAX,
        steps: 1,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["reason"], PAUSED, "{result}");
    assert_eq!(ops(&result), ["type"]);
    assert_eq!(harness.page.0.lock().unwrap().performs.len(), 1);
}

#[test]
fn an_action_the_users_pause_held_back_is_decided_again() {
    let form = Form {
        hold: 1,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(ops(&result), ["type", "click", "done"]);
    assert_eq!(harness.page.0.lock().unwrap().performs.len(), 2);
}

#[test]
fn what_the_user_steers_with_joins_the_goal() {
    let form = Form {
        steer: vec![STEER.to_owned()],
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["status"], "done", "{result}");
    let requests = harness.requests.lock().unwrap();
    assert!(state(&requests[0]).contains(&format!("Guidance: {STEER}")));
    assert!(
        requests
            .iter()
            .all(|request| state(request).contains(STEER))
    );
    let run = result["run"].as_str().map(str::to_owned);
    assert!(
        harness
            .page
            .0
            .lock()
            .unwrap()
            .observers
            .iter()
            .all(|observer| *observer == run)
    );
}

#[test]
fn guidance_the_engine_cannot_act_on_stops_quoting_it() {
    let answers: Box<Answers> = Box::new(|request| {
        Ok(reply(
            request,
            &[(ask::OPERATION, "click", 0.5), ("click_target", "e2", 0.9)],
            0.0,
        ))
    });
    let form = Form {
        email: Some(EMAIL.to_owned()),
        steer: vec![STEER.to_owned()],
        ..Form::default()
    };
    let harness = harness(form, false, answers, None);

    let result = run(&harness, spec(&[]), false);

    assert_eq!(result["needs"], "guidance", "{result}");
    assert_eq!(result["reason"], unheeded(STEER));
}

#[test]
fn a_human_check_hands_the_tab_to_the_user() {
    let answers: Box<Answers> =
        Box::new(|request| Ok(reply(request, &[(ask::CHALLENGE, ask::HANDOFF, SURE)], 0.0)));
    let form = Form {
        challenge: true,
        ..Form::default()
    };
    let harness = harness(form, false, answers, None);

    let result = run(&harness, spec(&[]), false);

    assert_eq!(result["status"], "waiting", "{result}");
    assert_eq!(result["needs"], "user");
    assert_eq!(result["reason"], CHALLENGE_HANDOFF);
    assert_eq!(result["hold"], HOLD);
    let statuses: Vec<StepStatus> = shown_steps(&harness)
        .iter()
        .map(|step| step.status)
        .collect();
    assert_eq!(statuses, [StepStatus::Waiting]);
    assert_eq!(
        handoffs(&harness),
        [(Some(TAB.to_owned()), CHALLENGE_HANDOFF.to_owned())]
    );
    assert_eq!(ended(&harness), Some(None));
}

#[test_case(BrowserDriver::Decisions ; "engine")]
#[test_case(BrowserDriver::Agent ; "agent")]
fn a_tab_the_user_took_over_waits_for_them_without_a_new_handoff(driver: BrowserDriver) {
    let form = Form {
        taken: true,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);
    let driven = RunSpec {
        driver: Some(driver),
        ..spec(&[])
    };

    let result = run(&harness, driven, false);

    assert_eq!(result["status"], "waiting", "{result}");
    assert_eq!(result["needs"], "user");
    assert_eq!(result["reason"], TAKEN_OVER);
    assert_eq!(
        (&result["tab"], &result["hold"]),
        (&json!(TAB), &json!(HOLD))
    );
    assert!(harness.requests.lock().unwrap().is_empty());
    assert!(handoffs(&harness).is_empty());
}

#[test]
fn a_run_that_starts_on_a_tab_the_user_took_over_waits_for_them() {
    let form = Form {
        taken_before_start: true,
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    let result = run(&harness, spec(&[]), false);

    assert_eq!(result["status"], "waiting", "{result}");
    assert_eq!(result["reason"], TAKEN_OVER);
    assert_eq!(
        (&result["tab"], &result["hold"]),
        (&json!(TAB), &json!(HOLD))
    );
    assert!(handoffs(&harness).is_empty());
}

#[test_case(BrowserDriver::Decisions ; "engine")]
#[test_case(BrowserDriver::Agent ; "agent")]
fn a_tab_the_user_holds_for_another_session_blocks_the_run(driver: BrowserDriver) {
    let refusal = BrowserError::UserControls(TAB.to_owned()).to_string();
    let form = Form {
        refusal: Some(refusal.clone()),
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);
    let driven = RunSpec {
        driver: Some(driver),
        ..spec(&[])
    };

    let result = run(&harness, driven, false);

    assert_eq!(result["status"], "blocked", "{result}");
    assert_eq!(result["reason"], refusal);
    assert!(handoffs(&harness).is_empty());
}

#[test]
fn each_decision_shows_its_target_and_the_likeliest_actions() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);

    run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    let shown = shown_steps(&harness);
    let statuses: Vec<StepStatus> = shown.iter().map(|step| step.status).collect();
    assert_eq!(
        statuses,
        [StepStatus::Acting, StepStatus::Acting, StepStatus::Done]
    );
    assert_eq!(shown[0].op.as_deref(), Some("type"));
    assert_eq!(shown[0].target, Some([0.0, 0.0, 10.0, 10.0]));
    assert_eq!(shown[0].top[0].label, "type \"Email\"");
    assert!(shown[0].top.len() <= MAX_LIKELY);
    assert!(matches!(events(&harness)[0], RunEvent::Start { .. }));
}

fn resume(stopped: &Value, text: &str) -> RunSpec {
    RunSpec {
        resume: stopped["run"].as_str().map(str::to_owned),
        text: Some(text.to_owned()),
        ..RunSpec::default()
    }
}

#[test]
fn text_resumed_for_a_field_that_moved_is_asked_for_again() {
    let harness = harness(Form::default(), false, filling(ask::COMPOSE, SURE), None);
    let stopped = run(&harness, spec(&[]), false);
    harness.page.0.lock().unwrap().page_key = Some(OTHER_PAGE.to_owned());

    let resumed = run(&harness, resume(&stopped, EMAIL), false);

    assert_eq!(resumed["needs"], "text", "{resumed}");
    assert_eq!(resumed["reason"], FIELD_MOVED);
    assert!(harness.page.0.lock().unwrap().performs.is_empty());
}

#[test]
fn an_input_typed_into_a_password_field_goes_into_no_other() {
    let asked = AtomicUsize::new(0);
    let answers: Box<Answers> = Box::new(move |request| {
        let target = match asked.fetch_add(1, Ordering::SeqCst) {
            0 => "e3",
            _ => "e1",
        };
        Ok(reply(
            request,
            &[
                (ask::OPERATION, "type", SURE),
                ("type_target", target, SURE),
                (ask::TYPE_VALUE, "i1", SURE),
            ],
            0.0,
        ))
    });
    let form = Form {
        password: true,
        ..Form::default()
    };
    let harness = harness(form, false, answers, None);

    let result = run(&harness, spec(&[(EMAIL_KEY, EMAIL)]), false);

    assert_eq!(result["reason"], SECRET_INPUT, "{result}");
    assert_eq!(result["field"]["element"], "e1");
    assert_eq!(harness.page.0.lock().unwrap().performs.len(), 1);
}

#[test]
fn a_confirming_look_off_the_allowed_origins_reaches_no_engine() {
    let answers: Box<Answers> =
        Box::new(|request| Ok(reply(request, &[(ask::OPERATION, ask::DONE, SURE)], SURE)));
    let form = Form {
        away_after: Some(1),
        ..Form::default()
    };
    let harness = harness(form, false, answers, None);
    let fenced = RunSpec {
        allowed_origins: Some(vec![PAGE_URL.to_owned()]),
        ..spec(&[])
    };

    let result = run(&harness, fenced, false);

    assert_eq!(result["reason"], OUTSIDE_ORIGINS, "{result}");
    assert_eq!(harness.requests.lock().unwrap().len(), 1);
}

#[test]
fn crops_of_another_page_never_reach_the_engine() {
    let answers: Box<Answers> = Box::new(|request| {
        Ok(reply(
            request,
            &[(ask::OPERATION, "click", 0.7), ("click_target", "e2", 0.9)],
            SURE,
        ))
    });
    let form = Form {
        crop_page_key: Some(OTHER_PAGE.to_owned()),
        ..Form::default()
    };
    let harness = harness(form, true, answers, None);
    let capped = RunSpec {
        max_decisions: Some(2),
        ..spec(&[])
    };

    let result = run(&harness, capped, true);

    assert_eq!(result["reason"], DECISION_LIMIT, "{result}");
    let requests = harness.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.questions.contains_key(FIRST_CANDIDATE))
    );
}

#[test]
fn a_cancelled_call_ends_the_drive_and_keeps_the_run() {
    let (block, reached) = channel::bounded(1);
    let form = Form {
        block: Some(block),
        ..Form::default()
    };
    let harness = harness(form, false, filling("i1", SURE), None);

    smol::block_on(future::or(
        async {
            let _ = harness
                .driver
                .call(spec(&[(EMAIL_KEY, EMAIL)]), false)
                .await;
        },
        async {
            let _ = reached.recv().await;
        },
    ));

    assert_eq!(ended(&harness), Some(None));
    let started = events(&harness).into_iter().find_map(|event| match event {
        RunEvent::Start { run, .. } => Some(run),
        _ => None,
    });
    harness.page.0.lock().unwrap().block = None;
    let resumed = run(
        &harness,
        RunSpec {
            resume: started,
            ..RunSpec::default()
        },
        false,
    );
    assert_eq!(resumed["status"], "done", "{resumed}");
}

#[test]
fn a_run_with_too_many_inputs_is_refused() {
    let harness = harness(Form::default(), false, filling("i1", SURE), None);
    let names: Vec<String> = (0..=MAX_INPUTS).map(|index| format!("k{index}")).collect();
    let inputs: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), EMAIL)).collect();

    let refused = smol::block_on(harness.driver.call(spec(&inputs), false));

    assert_eq!(refused, Err(AgentError::from(too_many_inputs())));
    assert!(harness.requests.lock().unwrap().is_empty());
}
