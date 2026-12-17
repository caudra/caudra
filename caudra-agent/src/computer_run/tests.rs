//! Runs replayed on recorded desktop frames: each frame keeps the image helper's raw output and
//! the elements the server shows of it, which `caudra-computer` checks against each other, and
//! each scenario scripts the engine's answers, the desktop's replies, and the inputs it expects.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Cursor;
use std::path::Path;
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::codrive::{RunControl, RunEvent, StepStatus};
use caudra_browser::marks::PNG;
use caudra_config::decisions::{
    DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
};
use caudra_decision::{
    Answer, Capabilities, ChoiceAnswer, DecisionEngine, DecisionError, DecisionRequest,
    DecisionResponse, NoulAnswer, QuestionType, Usage,
};
use caudra_storage::StateDir;
use image::{ImageFormat, Rgba, RgbaImage};
use serde::Deserialize;
use serde_json::{Value, json};
use test_case::test_case;

use super::ask;
use super::drive::{
    EFFECT_UNKNOWN, HOLD_POLL, NO_EVIDENCE, NO_FOCUSED_FIELD, NOT_CONFIRMED, PAUSED, SCREEN_ONLY,
    SENSITIVE_FIELD, TAKEN_OVER, TIME_LIMIT, UNCHANGED_LIMIT,
};
use super::grid::{GRID_IMAGE, Region};
use super::{Driver, NO_ENGINE, Run, RunSpec};
use crate::decisions::Decisions;
use crate::engine_run::{ACT_CONFIDENCE, Clock, Compose, Composed, GIVEN, NOT_WAITING_FOR_TEXT};
use crate::tools::native::computer::wire::{
    AgentCall, AgentReply, AgentRequest, ElementReply, MarksReply, ObserveReply, RUN_PAUSED,
    ScreenshotReply,
};
use crate::tools::native::computer::{Answer as Reply, ComputerReach};

pub(super) const GOAL: &str = "Save the document";
const FIXTURES: &str = include_str!("fixtures/scenarios.json");
/// Answers a live engine gave on a KVM desktop, one JSON object a line, images by digest.
const CALIBRATION: &str = include_str!("fixtures/calibration.jsonl");
const CALIBRATION_REFERENCE: &str = include_str!("fixtures/calibration-reference.json");
const CALIBRATED_SETS: usize = 3;
/// The probability above which a goal answer reads as met.
const HALF: f64 = 0.5;
const NAME: &str = "desk";
const COMPUTER_ID: &str = "cmp_desk";
const SESSION: &str = "s1";
const ENDPOINT: &str = "http://127.0.0.1:9/v1";
const SURE: f64 = 0.95;
const NO_ANSWER: &str = "the script has no answer left";
const STEER: &str = "press save";
const SECRET: &str = "s3cret";
const CONTROL: u64 = 7;
const SCREEN_IMAGE: &str = "screen";
/// A desktop twice the screenshot's size, so a step's target scales into it.
const LARGE_DESKTOP: (u32, u32) = (2560, 1600);
const SHADE_STEP: u8 = 40;

#[derive(Debug, Deserialize)]
struct Fixtures {
    shot: [u32; 2],
    helpers: BTreeMap<String, Value>,
    frames: BTreeMap<String, Frame>,
    scenarios: Vec<Scenario>,
}

/// One look at the desktop: the helper output it was read from, the screenshot's shade, and the
/// elements the server shows.
#[derive(Debug, Clone, Deserialize)]
struct Frame {
    helper: String,
    shade: u8,
    elements: Vec<ElementReply>,
}

#[derive(Debug, Clone, Deserialize)]
struct Scenario {
    name: String,
    sees: bool,
    #[serde(default)]
    inputs: BTreeMap<String, String>,
    #[serde(default)]
    control: Option<u64>,
    /// The control generation the desktop answers once the user took it.
    #[serde(default)]
    taken: Option<u64>,
    /// The frame each observation shows in turn, the last one again after.
    observe: Vec<String>,
    answers: Vec<Value>,
    replies: Vec<Value>,
    sent: Vec<Value>,
    status: String,
    #[serde(default)]
    reason: Option<String>,
}

static RECORDED: LazyLock<Fixtures> = LazyLock::new(|| serde_json::from_str(FIXTURES).unwrap());

fn scenario(name: &str) -> Scenario {
    RECORDED
        .scenarios
        .iter()
        .find(|scenario| scenario.name == name)
        .cloned()
        .unwrap()
}

fn reason(name: &str) -> &'static str {
    match name {
        "UNCHANGED_LIMIT" => UNCHANGED_LIMIT,
        "NO_FOCUSED_FIELD" => NO_FOCUSED_FIELD,
        "NO_EVIDENCE" => NO_EVIDENCE,
        "SCREEN_ONLY" => SCREEN_ONLY,
        "TAKEN_OVER" => TAKEN_OVER,
        other => panic!("no reason named {other}"),
    }
}

pub(crate) fn element(id: &str, role: &str, label: &str, states: &[&str]) -> ElementReply {
    ElementReply {
        id: id.to_owned(),
        role: role.to_owned(),
        label: label.to_owned(),
        center: [10, 20],
        states: states.iter().map(|state| (*state).to_owned()).collect(),
        text: None,
    }
}

pub(crate) fn observation(elements: Vec<ElementReply>) -> ObserveReply {
    ObserveReply {
        observation: "obs-1".to_owned(),
        window: Some("Untitled 1 - Mousepad".to_owned()),
        screenshot_only: elements.is_empty(),
        elements,
        truncated: false,
        reason: None,
        screenshot: ScreenshotReply {
            png: None,
            unchanged_since: None,
            width: RECORDED.shot[0],
            height: RECORDED.shot[1],
            screenshot_id: "shot-1".to_owned(),
        },
        marks: None,
        marks_error: None,
        run: None,
    }
}

pub(crate) fn run() -> Run {
    Run::new(GOAL.to_owned(), &RunSpec::default(), None)
}

pub(crate) fn screen_png(width: u32, height: u32) -> Vec<u8> {
    shaded_png(width, height, 0)
}

fn shaded_png(width: u32, height: u32, shade: u8) -> Vec<u8> {
    let value = shade.wrapping_mul(SHADE_STEP);
    let image = RgbaImage::from_pixel(width, height, Rgba([value, value, value, 255]));
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    png
}

/// The desktop a run drives: it shows the scenario's frames in turn, answers inputs as scripted,
/// and keeps what the run sent and told its viewers.
#[derive(Default)]
struct Desk {
    frames: BTreeMap<String, Frame>,
    observe: Vec<String>,
    observed: usize,
    replies: VecDeque<Value>,
    inputs: Vec<AgentRequest>,
    events: Vec<RunEvent>,
    /// The control generation the desktop answers.
    control: Option<u64>,
    /// Observations that show the run paused, `usize::MAX` for a pause that never ends.
    paused: usize,
    /// Inputs the user's pause holds back.
    hold: usize,
    steer: Vec<String>,
    size: (u32, u32),
    pngs: HashMap<u8, String>,
}

impl Desk {
    fn png(&mut self, shade: u8) -> String {
        let [width, height] = RECORDED.shot;
        self.pngs
            .entry(shade)
            .or_insert_with(|| STANDARD.encode(shaded_png(width, height, shade)))
            .clone()
    }

    fn observed(&mut self, marks: bool) -> ObserveReply {
        let index = self.observed.min(self.observe.len() - 1);
        let frame = self.frames[&self.observe[index]].clone();
        self.observed += 1;
        let png = self.png(frame.shade);
        let window = RECORDED.helpers[&frame.helper]["window"]["title"]
            .as_str()
            .map(str::to_owned);
        let control = RunControl {
            paused: self.paused > 0,
            step: false,
            steer: std::mem::take(&mut self.steer),
        };
        self.paused = self
            .paused
            .saturating_sub(usize::from(self.paused != usize::MAX));
        ObserveReply {
            observation: format!("obs-{}", self.observed),
            window,
            screenshot_only: frame.elements.is_empty(),
            elements: frame.elements,
            truncated: false,
            reason: None,
            screenshot: ScreenshotReply {
                png: Some(png.clone()),
                unchanged_since: None,
                width: RECORDED.shot[0],
                height: RECORDED.shot[1],
                screenshot_id: format!("shot-{}", self.observed),
            },
            marks: marks.then(|| MarksReply {
                mime: PNG.to_owned(),
                data: png,
            }),
            marks_error: None,
            run: Some(control),
        }
    }

    fn reply(&mut self, request: AgentRequest) -> Result<Value, String> {
        match request {
            AgentRequest::Observe { marks, .. } => Ok(json!(self.observed(marks))),
            AgentRequest::Desktop { .. } => Ok(json!({
                "computer": COMPUTER_ID,
                "width": self.size.0,
                "height": self.size.1,
            })),
            AgentRequest::Drive { event, .. } => {
                self.events.push(event);
                Ok(json!({}))
            }
            AgentRequest::Get { .. } => Ok(json!({ "id": COMPUTER_ID, "control": self.control })),
            request @ (AgentRequest::Act { .. }
            | AgentRequest::Click { .. }
            | AgentRequest::DoubleClick { .. }
            | AgentRequest::Key { .. }) => {
                if self.hold > 0 {
                    self.hold -= 1;
                    return Err(RUN_PAUSED.to_owned());
                }
                let act = matches!(request, AgentRequest::Act { .. });
                self.inputs.push(request);
                let reply = self.replies.pop_front().unwrap_or_else(|| match act {
                    true => json!({ "result": "changed" }),
                    false => json!({ "sent": 1, "changed": true }),
                });
                match reply["error"].as_str() {
                    Some(error) => Err(error.to_owned()),
                    None => Ok(reply),
                }
            }
            other => Err(format!("unexpected {other:?}")),
        }
    }
}

struct Reach(Mutex<Desk>);

impl ComputerReach for Reach {
    fn call(&self, call: AgentCall) -> Reply {
        let reply = match self.0.lock().unwrap().reply(call.request) {
            Ok(value) => AgentReply::Ok(value),
            Err(message) => AgentReply::Error(message),
        };
        Box::pin(async move { reply })
    }

    fn unavailable(&self) -> Option<String> {
        None
    }
}

/// An engine that answers each request with the next scripted answer and keeps every request.
struct Scripted {
    sees: bool,
    answers: Mutex<VecDeque<Value>>,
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
        let answer = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(DecisionError::Rejected(NO_ANSWER))?;
        if let Some(status) = answer["http"].as_u64() {
            return Err(DecisionError::Http {
                status: u16::try_from(status).unwrap(),
                retry_after: None,
                detail: None,
            });
        }
        let picks: Vec<(String, String, f64)> =
            serde_json::from_value(answer["picks"].clone()).unwrap_or_default();
        Ok(reply(
            request,
            &picks,
            answer["met"].as_f64().unwrap_or(0.0),
        ))
    }
}

/// An answer to every question of `request`: each choice on what `picks` names at its
/// probability, the rest shared out, else on its first key; each predicate at `met`.
fn reply(request: &DecisionRequest, picks: &[(String, String, f64)], met: f64) -> DecisionResponse {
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
                        .map_or((keys[0].as_str(), 1.0), |(_, choice, p)| {
                            (choice.as_str(), *p)
                        });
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

struct Harness {
    reach: Arc<Reach>,
    engine: Arc<Mutex<VecDeque<Value>>>,
    requests: Arc<Mutex<Vec<DecisionRequest>>>,
    clock: Arc<Instantly>,
    driver: Driver,
    _root: tempfile::TempDir,
}

impl Harness {
    fn desk(&self) -> std::sync::MutexGuard<'_, Desk> {
        self.reach.0.lock().unwrap()
    }

    fn answer(&self, answers: &[Value]) {
        self.engine.lock().unwrap().extend(answers.iter().cloned());
    }

    fn call(&self, spec: RunSpec) -> Value {
        smol::block_on(self.driver.call(spec, false)).unwrap()
    }
}

fn harness(desk: Desk, sees: bool, answers: &[Value], control: Option<u64>) -> Harness {
    let root = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let engine = Scripted {
        sees,
        answers: Mutex::new(answers.iter().cloned().collect()),
        requests: Arc::clone(&requests),
    };
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let reach = Arc::new(Reach(Mutex::new(desk)));
    let clock = Arc::new(Instantly::default());
    let driver = Driver {
        reach: Arc::clone(&reach) as Arc<dyn ComputerReach>,
        name: NAME.to_owned(),
        computer: Some(COMPUTER_ID.to_owned()),
        control,
        directory: root.path().to_path_buf(),
        decisions: Some(decisions(root.path(), engine, &queue)),
        composer: Arc::new(Writer::default()),
        progress: Box::new(|_| {}),
        session: Some(SESSION.to_owned()),
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        deadline: None,
    };
    Harness {
        reach,
        engine: queue,
        requests,
        clock,
        driver,
        _root: root,
    }
}

/// The engine's later answers come from `queue` once the scripted ones run out.
fn decisions(root: &Path, engine: Scripted, queue: &Arc<Mutex<VecDeque<Value>>>) -> Decisions {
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
    config.features.computer = FeatureMode::Enforce;
    let engine = Queued {
        engine,
        queue: Arc::clone(queue),
    };
    Decisions::with_engine(config, &StateDir::from_path(root.into()), engine).unwrap()
}

/// [`Scripted`], refilled from `queue` between calls.
struct Queued {
    engine: Scripted,
    queue: Arc<Mutex<VecDeque<Value>>>,
}

#[async_trait]
impl DecisionEngine for Queued {
    fn capabilities(&self) -> Capabilities {
        self.engine.capabilities()
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError> {
        let more: Vec<Value> = self.queue.lock().unwrap().drain(..).collect();
        self.engine.answers.lock().unwrap().extend(more);
        self.engine.decide(request, deadline).await
    }
}

fn desk(frames: &[&str]) -> Desk {
    Desk {
        frames: RECORDED.frames.clone(),
        observe: frames.iter().map(|frame| (*frame).to_owned()).collect(),
        size: (RECORDED.shot[0], RECORDED.shot[1]),
        ..Desk::default()
    }
}

fn spec(inputs: BTreeMap<String, String>) -> RunSpec {
    RunSpec {
        name: NAME.to_owned(),
        goal: Some(GOAL.to_owned()),
        inputs,
        ..RunSpec::default()
    }
}

fn replayed(scenario: &Scenario) -> (Harness, Value) {
    let mut desk = desk(
        &scenario
            .observe
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    desk.replies = scenario.replies.iter().cloned().collect();
    desk.control = scenario.taken.or(scenario.control);
    let harness = harness(desk, scenario.sees, &scenario.answers, scenario.control);
    let result = harness.call(spec(scenario.inputs.clone()));
    (harness, result)
}

fn sent(harness: &Harness) -> Vec<Value> {
    harness
        .desk()
        .inputs
        .iter()
        .map(|input| serde_json::to_value(input).unwrap())
        .collect()
}

#[test_case("delayed_feedback" ; "delayed_feedback")]
#[test_case("unrelated_animation" ; "unrelated_animation")]
#[test_case("uncertain_delivery" ; "uncertain_delivery")]
#[test_case("duplicate_actions" ; "duplicate_actions")]
#[test_case("grid_fallback" ; "grid_fallback")]
#[test_case("typing_into_the_focused_field" ; "typing_into_the_focused_field")]
#[test_case("no_focused_field" ; "no_focused_field")]
#[test_case("done_without_evidence" ; "done_without_evidence")]
#[test_case("screen_only_to_a_blind_engine" ; "screen_only_to_a_blind_engine")]
#[test_case("takeover_mid_run" ; "takeover_mid_run")]
fn a_recorded_scenario_sends_exactly_its_inputs(name: &str) {
    let scenario = scenario(name);

    let (harness, result) = replayed(&scenario);

    assert_eq!(result["status"], scenario.status, "{result}");
    if let Some(name) = &scenario.reason {
        assert_eq!(result["reason"], reason(name), "{result}");
    }
    let sent = sent(&harness);
    assert_eq!(sent.len(), scenario.sent.len(), "{sent:?}");
    for (sent, expected) in sent.iter().zip(&scenario.sent) {
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&sent[key], value, "{key} of {sent}");
        }
    }
    assert!(
        harness.engine.lock().unwrap().is_empty()
            && harness.requests.lock().unwrap().len() == scenario.answers.len(),
        "the engine was asked {} times for {} answers",
        harness.requests.lock().unwrap().len(),
        scenario.answers.len()
    );
}

#[test]
fn a_grid_level_shows_the_engine_its_region_and_never_the_marked_screen() {
    let (harness, _) = replayed(&scenario("grid_fallback"));

    let images: Vec<Vec<String>> = harness
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            request
                .images
                .iter()
                .map(|image| image.id.clone())
                .collect()
        })
        .collect();
    assert_eq!(images[0], [SCREEN_IMAGE]);
    assert!(
        images[1..4].iter().all(|ids| ids == &[GRID_IMAGE]),
        "{images:?}"
    );
}

#[test]
fn an_uncertain_input_holds_every_input_back_until_the_screen_changes() {
    let (harness, result) = replayed(&scenario("uncertain_delivery"));

    let outcome = result["steps"][0]["outcome"].as_str().unwrap();
    assert!(outcome.starts_with(EFFECT_UNKNOWN), "{outcome}");
    assert!(*harness.clock.0.lock().unwrap() > Duration::ZERO);
}

#[test]
fn a_run_without_an_engine_is_refused() {
    let mut harness = harness(desk(&["editor"]), false, &[], None);
    harness.driver.decisions = None;

    let refused = smol::block_on(harness.driver.call(spec(BTreeMap::new()), false));

    assert_eq!(refused, Err(NO_ENGINE.to_owned()));
    assert!(harness.desk().events.is_empty());
}

#[test]
fn a_run_taken_over_waits_for_the_user_then_resumes_with_guidance() {
    let scenario = scenario("takeover_mid_run");
    let (harness, held) = replayed(&scenario);
    let waiting = harness.desk().events.iter().find_map(|event| match event {
        RunEvent::End { waiting, .. } => Some(waiting.clone()),
        _ => None,
    });
    assert_eq!(waiting, Some(Some(TAKEN_OVER.to_owned())));
    harness.desk().observe = vec!["saved".to_owned()];
    harness.desk().observed = 0;
    harness.answer(&[
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": SURE }),
    ]);

    let resumed = harness.call(RunSpec {
        name: NAME.to_owned(),
        resume: held["run"].as_str().map(str::to_owned),
        guidance: Some(STEER.to_owned()),
        ..RunSpec::default()
    });

    assert_eq!(resumed["status"], "done", "{resumed}");
    let requests = harness.requests.lock().unwrap();
    let state = requests.last().unwrap().state.to_string();
    assert!(state.contains(&format!("Guidance: {STEER}")), "{state}");
    assert_eq!(harness.desk().inputs.len(), 1);
}

#[test]
fn a_paused_run_waits_for_the_user_then_acts() {
    let mut paused = desk(&["editor", "saved"]);
    paused.paused = 2;
    let answers = [
        json!({ "picks": [["operation", "key", SURE], ["key_target", "save", SURE]] }),
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": SURE }),
    ];
    let harness = harness(paused, false, &answers, None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(*harness.clock.0.lock().unwrap(), HOLD_POLL * 2);
    assert_eq!(harness.desk().inputs.len(), 1);
}

#[test]
fn the_goal_check_judges_the_screen_without_the_steps_so_far() {
    let answers = [
        json!({ "picks": [["operation", "key", SURE], ["key_target", "save", SURE]] }),
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": 0.5 }),
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": SURE }),
    ];
    let frames = ["editor", "saved", "saved", "saved", "typed"];
    let harness = harness(desk(&frames), false, &answers, None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["status"], "done", "{result}");
    let requests = harness.requests.lock().unwrap();
    let (goal_checks, steps): (Vec<_>, Vec<_>) = requests
        .iter()
        .partition(|request| request.questions.contains_key(ask::GOAL_MET));
    assert_eq!(goal_checks.len(), 2);
    assert!(
        steps
            .last()
            .is_some_and(|step| step.state.to_string().contains(NOT_CONFIRMED))
    );
    for check in goal_checks {
        let state = check.state.to_string();
        assert!(
            !state.contains(NOT_CONFIRMED) && state.contains(GOAL),
            "{state}"
        );
    }
}

#[test]
fn a_pause_that_never_ends_stops_for_the_user_without_input() {
    let mut paused = desk(&["editor"]);
    paused.paused = usize::MAX;
    let harness = harness(paused, false, &[], None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["reason"], PAUSED);
    assert!(harness.desk().inputs.is_empty());
    assert!(harness.requests.lock().unwrap().is_empty());
}

#[test]
fn an_input_the_pause_held_back_is_tried_again() {
    let mut held = desk(&["editor", "editor", "saved"]);
    held.hold = 1;
    let answers = [
        json!({ "picks": [["operation", "key", SURE], ["key_target", "save", SURE]] }),
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": SURE }),
    ];
    let harness = harness(held, false, &answers, None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(harness.desk().inputs.len(), 1);
}

#[test]
fn the_time_limit_stops_a_run_before_it_decides() {
    let harness = harness(desk(&["editor"]), false, &[], None);

    let result = harness.call(RunSpec {
        max_seconds: Some(0),
        ..spec(BTreeMap::new())
    });

    assert_eq!(result["reason"], TIME_LIMIT);
    assert!(harness.requests.lock().unwrap().is_empty());
}

#[test]
fn what_the_user_steers_with_reaches_the_next_decision() {
    let mut steered = desk(&["editor"]);
    steered.steer = vec![STEER.to_owned()];
    let harness = harness(
        steered,
        false,
        &[json!({ "picks": [["operation", "blocked", SURE]] })],
        None,
    );

    harness.call(spec(BTreeMap::new()));

    let requests = harness.requests.lock().unwrap();
    assert!(
        requests[0]
            .state
            .to_string()
            .contains(&format!("Guidance: {STEER}"))
    );
}

#[test]
fn viewers_see_the_target_in_desktop_pixels() {
    let mut large = desk(&["editor", "saved"]);
    large.size = LARGE_DESKTOP;
    let answers = [
        json!({ "picks": [["operation", "click", SURE], ["click_target", "e2", SURE]] }),
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": SURE }),
    ];
    let harness = harness(large, false, &answers, None);

    harness.call(spec(BTreeMap::new()));

    let desk = harness.desk();
    let acting = desk.events.iter().find_map(|event| match event {
        RunEvent::Step { step, .. } if step.status == StepStatus::Acting => step.target,
        _ => None,
    });
    assert_eq!(acting, Some([244.0, 94.0, 32.0, 32.0]));
    assert!(matches!(desk.events.first(), Some(RunEvent::Start { .. })));
    assert!(matches!(
        desk.events.last(),
        Some(RunEvent::End { waiting: None, .. })
    ));
}

#[test]
fn an_endpoint_that_refuses_images_is_asked_with_text_only() {
    let answers = [
        json!({ "http": 400 }),
        json!({ "picks": [["operation", "key", SURE], ["key_target", "save", SURE]] }),
    ];
    let harness = harness(desk(&["editor"]), true, &answers, None);

    harness.call(RunSpec {
        max_steps: Some(1),
        ..spec(BTreeMap::new())
    });

    let requests = harness.requests.lock().unwrap();
    assert!(!requests[0].images.is_empty());
    assert!(requests[1].images.is_empty());
}

#[test]
fn a_password_field_takes_only_the_text_the_caller_resumes_with() {
    let mut password = RECORDED.frames["unfocused"].clone();
    password.elements[0] = ElementReply {
        role: "password text".to_owned(),
        label: "Password".to_owned(),
        ..password.elements[0].clone()
    };
    let mut locked = desk(&["password"]);
    locked.frames.insert("password".to_owned(), password);
    let typing = json!({ "picks": [["operation", "type", SURE], ["type_target", "e1", SURE]] });
    let harness = harness(locked, false, slice::from_ref(&typing), None);

    let held = harness.call(spec(BTreeMap::new()));
    assert_eq!(held["reason"], SENSITIVE_FIELD, "{held}");
    assert!(harness.desk().inputs.is_empty());
    harness.answer(&[typing]);
    let resumed = harness.call(RunSpec {
        name: NAME.to_owned(),
        resume: held["run"].as_str().map(str::to_owned),
        text: Some(SECRET.to_owned()),
        max_steps: Some(1),
        ..RunSpec::default()
    });

    assert_eq!(resumed["steps"][0]["value"], GIVEN, "{resumed}");
    let sent = sent(&harness);
    assert_eq!(sent[0]["text"], SECRET);
    let requests = harness.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.state.to_string().contains(SECRET))
    );
}

#[test]
fn text_for_a_run_not_waiting_for_any_is_refused() {
    let (harness, held) = replayed(&scenario("takeover_mid_run"));

    let refused = smol::block_on(harness.driver.call(
        RunSpec {
            name: NAME.to_owned(),
            resume: held["run"].as_str().map(str::to_owned),
            text: Some(SECRET.to_owned()),
            ..RunSpec::default()
        },
        false,
    ));

    assert_eq!(refused, Err(NOT_WAITING_FOR_TEXT.to_owned()));
}

#[test]
fn a_step_call_sends_one_input_at_most() {
    let answers =
        [json!({ "picks": [["operation", "click", SURE], ["click_target", "e2", SURE]] })];
    let harness = harness(desk(&["editor", "saved"]), false, &answers, Some(CONTROL));

    let result = smol::block_on(harness.driver.call(spec(BTreeMap::new()), true)).unwrap();

    assert_eq!(result["status"], "stepped", "{result}");
    assert_eq!(harness.desk().inputs.len(), 1);
}

/// What a calibration row answered: which question set, on which screenshot, and for a grid
/// level, the cells it descended through.
#[derive(Debug, Deserialize)]
struct Calibrated {
    set: Asked,
    screen: String,
    #[serde(default)]
    cells: Vec<usize>,
    answers: BTreeMap<String, Calibration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Asked {
    Step,
    Goal,
    Grid,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Calibration {
    Choice {
        choice: String,
        p: BTreeMap<String, f64>,
    },
    Met {
        met: f64,
    },
}

/// The reference the calibration answers are scored against, kept apart from them so a corrected
/// box rescores the recorded answers without the engine.
#[derive(Debug, Deserialize)]
struct CalibrationReference {
    width: u32,
    height: u32,
    states: HashMap<String, Truth>,
    screens: HashMap<String, String>,
}

/// What a screen should be answered with: the operation toward the goal, the box its target lies
/// in, in screenshot pixels, and whether it shows the goal met.
#[derive(Debug, Deserialize)]
struct Truth {
    operation: String,
    #[serde(default)]
    target: Option<[u32; 4]>,
    #[serde(default)]
    met: Option<bool>,
}

/// Whether `row` matches the reference, and how sure the engine was of what it answered.
fn scored(row: &Calibrated, reference: &CalibrationReference) -> (bool, f64) {
    let truth = &reference.states[&reference.screens[&row.screen]];
    let question = match row.set {
        Asked::Step => ask::OPERATION,
        Asked::Goal => ask::GOAL_MET,
        Asked::Grid => ask::CELL,
    };
    match (row.set, &row.answers[question]) {
        (Asked::Goal, Calibration::Met { met }) => {
            (truth.met == Some(*met >= HALF), met.max(1.0 - met))
        }
        (Asked::Step, Calibration::Choice { choice, p }) => (*choice == truth.operation, p[choice]),
        (Asked::Grid, Calibration::Choice { choice, p }) => {
            let [x, y, width, height] = truth.target.unwrap();
            let center = (x + width / 2, y + height / 2);
            let region = row
                .cells
                .iter()
                .fold(Region::SCREEN, |region, index| region.cell(*index));
            let expected = (0..ask::CELLS)
                .find(|index| {
                    region
                        .cell(*index)
                        .holds(center, reference.width, reference.height)
                })
                .map_or_else(|| ask::NONE.to_owned(), ask::cell_key);
            (*choice == expected, p[choice])
        }
        (set, answer) => panic!("a {set:?} row answered {answer:?}"),
    }
}

#[test]
fn no_recorded_engine_answer_that_misses_the_reference_reaches_the_act_threshold() {
    let reference: CalibrationReference = serde_json::from_str(CALIBRATION_REFERENCE).unwrap();
    let mut tally: BTreeMap<Asked, (usize, usize, f64, f64)> = BTreeMap::new();
    let mut confident_misses = Vec::new();

    for (line, row) in CALIBRATION.lines().enumerate() {
        let row: Calibrated = serde_json::from_str(row).unwrap();
        let (correct, confidence) = scored(&row, &reference);
        let (count, right, least, most) =
            tally.entry(row.set).or_insert((0, 0, f64::MAX, f64::MIN));
        *count += 1;
        *right += usize::from(correct);
        *least = least.min(confidence);
        *most = most.max(confidence);
        if !correct && confidence >= ACT_CONFIDENCE {
            confident_misses.push(line + 1);
        }
    }

    for (set, (count, right, least, most)) in &tally {
        eprintln!("{set:?}: {right} of {count} right, confidence {least:.2} to {most:.2}");
    }
    assert_eq!(tally.len(), CALIBRATED_SETS);
    assert!(
        confident_misses.is_empty(),
        "lines {confident_misses:?} miss the reference at or above {ACT_CONFIDENCE}"
    );
}
