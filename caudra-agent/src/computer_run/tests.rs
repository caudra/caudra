//! Runs replayed on recorded desktop frames: each frame keeps the image helper's raw output and
//! the elements the server shows of it, which `caudra-computer` checks against each other, and
//! each scenario scripts the engine's answers, the desktop's replies, and the inputs it expects.

use std::array;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Cursor;
use std::mem;
use std::path::Path;
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::codrive::{RunControl, RunEvent, StepStatus};
use caudra_browser::marks::PNG;
use caudra_config::decisions::{
    DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
};
use caudra_config::spaces::SpaceContext;
use caudra_decision::{
    Answer, Capabilities, ChoiceAnswer, DecisionEngine, DecisionError, DecisionRequest,
    DecisionResponse, NoulAnswer, QuestionType, Usage,
};
use caudra_storage::StateDir;
use futures_lite::future;
use image::{ImageFormat, Rgba, RgbaImage};
use serde::Deserialize;
use serde_json::{Value, json};
use test_case::test_case;

use super::ask;
use super::drive::{
    EFFECT_UNKNOWN, EFFECT_UNSEEN, FIELD_UNTOLD, HOLD_POLL, NO_EVIDENCE, NO_FOCUSED_ELEMENT,
    NOT_CONFIRMED, OUTSIDE_APPS, PAUSED, RUN_ENDED, SCREEN_ONLY, SENSITIVE_FIELD, SPEND_LIMIT,
    TAKEN_OVER, TIME_LIMIT, UNCHANGED_LIMIT,
};
use super::grid::{self, GRID_IMAGE, MAX_LEVELS, Region};
use super::{ANOTHER_COMPUTER, Driver, NO_ENGINE, Run, RunSpec};
use crate::decisions::Decisions;
use crate::engine_run::{ACT_CONFIDENCE, Clock, Compose, Composed, GIVEN, NOT_WAITING_FOR_TEXT};
use crate::tools::native::computer::wire::{
    AgentCall, AgentReply, AgentRequest, ElementReply, MULTI_LINE_STATE, MarksReply, ObserveReply,
    RUN_PAUSED, ScreenshotReply, TERMINAL_ROLE, USER_HOLDS_FIELD,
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
const BOOT: u64 = 3;
const LEASE: u64 = 41;
const SCREEN_IMAGE: &str = "screen";
/// A desktop twice the screenshot's size, so a step's target scales into it.
const LARGE_DESKTOP: (u32, u32) = (2560, 1600);
const SHADE_STEP: u8 = 40;
/// The panel's clock ticking over, inside the top strip a run's look leaves out.
const CLOCK_TICK: [u32; 4] = [1160, 4, 60, 18];
const LOST_REPLY: &str = "the connection to the server closed";
const CLICK_SAVE: [&str; 2] = [CLICK_TARGET, "e2"];
const CLICK_TEXT: [&str; 2] = [CLICK_TARGET, "e1"];
const CLICK_TARGET: &str = "click_target";
const EDITOR: &str = "editor";
const MARKS_FAILED: &str = "the elements could not be marked";
const SAVED: &str = "saved";
const FIRST_FIELD: &str = "e1";
const PASSWORD_ROLE: &str = "password text";
const PROMPT: &str = "$ ";
const LISTED: &str = "$ ls\nnotes.txt\n$ ";
const COMMANDS: [&str; 2] = ["ls", "pwd"];
/// The `get` calls a run makes before it hears the goal is met: one before the step's decision
/// and one before the goal check's.
const GETS_BEFORE_THE_VERDICT: usize = 2;
/// Two steps and two goal checks, the second of which asks what the first asked.
const CACHED_RUN_DECISIONS: usize = 4;
const FIRST_SHOT: &str = "shot-a";
const SECOND_SHOT: &str = "shot-b";
const UNKNOWN_SHOT: &str = "shot-z";
const KEPT_PNG: &str = "iVBORw0KGgo=";
const MOUSEPAD: &str = "mousepad";
const MOUSEPAD_TITLE_CASE: &str = "Mousepad";
const OTHER_APP: &str = "firefox";
const LINKED_NODE: &str = "laptop-node";
const DELAYED_FEEDBACK: &str = "delayed_feedback";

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
        shell: false,
        text: None,
        field: None,
    }
}

pub(crate) fn observation(elements: Vec<ElementReply>) -> ObserveReply {
    ObserveReply {
        observation: "obs-1".to_owned(),
        window: Some("Untitled 1 - Mousepad".to_owned()),
        app: Some(MOUSEPAD.to_owned()),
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
            desktop: None,
            windows_error: None,
        },
        marks: None,
        marks_error: None,
        run: None,
        windows_unavailable: false,
    }
}

pub(crate) fn run() -> Run {
    Run::new(GOAL.to_owned(), &RunSpec::default(), None)
}

pub(crate) fn screen_png(width: u32, height: u32) -> Vec<u8> {
    shaded_png(width, height, 0)
}

fn shaded_png(width: u32, height: u32, shade: u8) -> Vec<u8> {
    painted_png(width, height, shade, None)
}

/// A `shade` screenshot with box `painted`, as `[x, y, width, height]`, in white.
fn painted_png(width: u32, height: u32, shade: u8, painted: Option<[u32; 4]>) -> Vec<u8> {
    let value = shade.wrapping_mul(SHADE_STEP);
    let mut image = RgbaImage::from_pixel(width, height, Rgba([value, value, value, 255]));
    if let Some([x, y, box_width, box_height]) = painted {
        for py in y..y + box_height {
            for px in x..x + box_width {
                image.put_pixel(px, py, Rgba([u8::MAX; 4]));
            }
        }
    }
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
    /// The apps each input was sent scoped to.
    scopes: Vec<Option<Vec<String>>>,
    /// The apps each look was scoped to.
    looked: Vec<Option<Vec<String>>>,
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
    /// The control generation the run was approved at, which every input must carry.
    approved: Option<u64>,
    /// Told once an input went out whose reply never comes back, as when the call is cancelled.
    stalled: Option<flume::Sender<()>>,
    /// The control generation the desktop moves to once the next input reaches it, as when the
    /// user takes it while the input goes out.
    taken: Option<u64>,
    /// Whether the user holds the desktop, at the generation it answers.
    held: bool,
    /// The `get` calls the desktop answers before the user holds it.
    gets_before_hold: Option<usize>,
    /// The observations the desktop answers before the user ends the run from its viewer.
    looks_before_end: Option<usize>,
    /// Whether marking the elements on the screenshot fails.
    unmarked: bool,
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
        let helper = &RECORDED.helpers[&frame.helper];
        let window = helper["window"]["title"].as_str().map(str::to_owned);
        let app = helper["app"].as_str().map(str::to_owned);
        let control = RunControl {
            paused: self.paused > 0,
            step: false,
            steer: mem::take(&mut self.steer),
        };
        let ended = match &mut self.looks_before_end {
            Some(0) => true,
            Some(looks) => {
                *looks -= 1;
                false
            }
            None => false,
        };
        self.paused = self
            .paused
            .saturating_sub(usize::from(self.paused != usize::MAX));
        ObserveReply {
            observation: format!("obs-{}", self.observed),
            window,
            app,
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
                desktop: None,
                windows_error: None,
            },
            marks: (marks && !self.unmarked).then(|| MarksReply {
                mime: PNG.to_owned(),
                data: png,
            }),
            marks_error: self.unmarked.then(|| MARKS_FAILED.to_owned()),
            run: (!ended).then_some(control),
            windows_unavailable: false,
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
            AgentRequest::Get { .. } => {
                match self.gets_before_hold {
                    Some(0) => self.held = true,
                    Some(gets) => self.gets_before_hold = Some(gets - 1),
                    None => {}
                }
                Ok(json!({
                "id": COMPUTER_ID,
                "control": self.control,
                    USER_HOLDS_FIELD: self.held,
                }))
            }
            request @ (AgentRequest::Act { .. }
            | AgentRequest::Click { .. }
            | AgentRequest::DoubleClick { .. }) => {
                if self.hold > 0 {
                    self.hold -= 1;
                    return Err(RUN_PAUSED.to_owned());
                }
                let act = matches!(request, AgentRequest::Act { .. });
                self.inputs.push(request);
                if let Some(taken) = self.taken.take() {
                    self.control = Some(taken);
                }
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
        let mut desk = self.0.lock().unwrap();
        assert_eq!(call.lease, Some(LEASE), "{:?}", call.request);
        if matches!(call.request, AgentRequest::Observe { .. }) {
            desk.looked.push(call.apps.clone());
        }
        assert_eq!(call.boot, Some(BOOT));
        if call.request.sends_input() {
            assert_eq!(call.control, desk.approved, "{:?}", call.request);
            desk.scopes.push(call.apps);
            if let Some(stalled) = desk.stalled.take() {
                desk.inputs.push(call.request);
                let _ = stalled.send(());
                return Box::pin(future::pending());
            }
        }
        let reply = match desk.reply(call.request) {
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

/// The side model: it writes its texts in turn, then nothing, and counts the calls.
#[derive(Default)]
struct Writer {
    texts: Mutex<VecDeque<String>>,
    calls: AtomicUsize,
}

impl Writer {
    fn writing(texts: &[&str]) -> Self {
        Self {
            texts: Mutex::new(texts.iter().map(|text| (*text).to_owned()).collect()),
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl Compose for Writer {
    async fn compose(&self, _prompt: &str) -> Result<Composed, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Composed {
            text: self.texts.lock().unwrap().pop_front(),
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
    fn desk(&self) -> MutexGuard<'_, Desk> {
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
    let reach = Arc::new(Reach(Mutex::new(Desk {
        approved: control,
        ..desk
    })));
    let clock = Arc::new(Instantly::default());
    let driver = Driver {
        reach: Arc::clone(&reach) as Arc<dyn ComputerReach>,
        name: NAME.to_owned(),
        node: None,
        computer: Some(COMPUTER_ID.to_owned()),
        boot: Some(BOOT),
        review: None,
        control,
        lease: LEASE,
        directory: root.path().to_path_buf(),
        decisions: Some(decisions(root.path(), engine, &queue)),
        composer: Arc::new(Writer::default()),
        progress: Box::new(|_| {}),
        session: Some(SESSION.to_owned()),
        space: SpaceContext::detached(),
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
    replayed_with(scenario, spec(scenario.inputs.clone()))
}

fn replayed_with(scenario: &Scenario, spec: RunSpec) -> (Harness, Value) {
    let mut desk = desk(
        &scenario
            .observe
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    desk.replies = scenario.replies.iter().cloned().collect();
    desk.control = scenario.control;
    desk.taken = scenario.taken;
    let harness = harness(desk, scenario.sees, &scenario.answers, scenario.control);
    let result = harness.call(spec);
    (harness, result)
}

fn apps(names: &[&str]) -> Option<Vec<String>> {
    Some(names.iter().map(|name| (*name).to_owned()).collect())
}

fn scoped(scenario: &Scenario, names: &[&str]) -> RunSpec {
    RunSpec {
        apps: apps(names),
        ..spec(scenario.inputs.clone())
    }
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
#[test_case("typing_into_the_field_that_holds_the_focus" ; "typing_into_the_field_that_holds_the_focus")]
#[test_case("typing_into_a_field_without_the_focus_clicks_it_first" ; "typing_into_a_field_without_the_focus_clicks_it_first")]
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
    let mut harness = harness(desk(&[EDITOR]), false, &[], None);
    harness.driver.decisions = None;

    let refused = smol::block_on(harness.driver.call(spec(BTreeMap::new()), false));

    assert_eq!(refused, Err(NO_ENGINE.to_owned()));
    assert!(harness.desk().events.is_empty());
}

#[test]
fn a_run_taken_over_waits_for_the_user_then_resumes_with_guidance() {
    let scenario = scenario("takeover_mid_run");
    let (mut harness, held) = replayed(&scenario);
    let waiting = harness.desk().events.iter().find_map(|event| match event {
        RunEvent::End { waiting, .. } => Some(waiting.clone()),
        _ => None,
    });
    assert_eq!(waiting, Some(Some(TAKEN_OVER.to_owned())));
    harness.desk().observe = vec![SAVED.to_owned()];
    harness.desk().observed = 0;
    harness.desk().approved = scenario.taken;
    harness.driver.control = scenario.taken;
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

#[test_case(&[MOUSEPAD] ; "its_app")]
#[test_case(&[OTHER_APP, MOUSEPAD_TITLE_CASE] ; "its_app_in_another_case")]
fn a_scoped_run_acts_in_a_window_of_its_apps(names: &[&str]) {
    let scenario = scenario(DELAYED_FEEDBACK);

    let (harness, result) = replayed_with(&scenario, scoped(&scenario, names));

    assert_eq!(result["status"], scenario.status, "{result}");
    assert_eq!(sent(&harness).len(), scenario.sent.len());
    let desk = harness.desk();
    let scopes = &desk.scopes;
    assert!(
        scopes.iter().all(|scope| *scope == apps(names)),
        "{scopes:?}"
    );
    assert!(!desk.looked.is_empty());
    assert!(desk.looked.iter().all(|scope| *scope == apps(names)));
}

#[test]
fn a_step_outside_the_runs_apps_stops_for_guidance_before_any_input() {
    let scenario = scenario(DELAYED_FEEDBACK);
    let (harness, held) = replayed_with(&scenario, scoped(&scenario, &[OTHER_APP]));

    assert_eq!(held["status"], "needs", "{held}");
    assert_eq!(held["needs"], "guidance", "{held}");
    assert_eq!(held["reason"], OUTSIDE_APPS);
    assert!(harness.desk().inputs.is_empty());
    assert!(harness.requests.lock().unwrap().is_empty());
}

#[test_case(Some(LINKED_NODE), BOOT; "another_node")]
#[test_case(None, BOOT + 1; "another_boot")]
fn a_run_resumes_only_on_the_machine_and_boot_it_started_on(node: Option<&str>, boot: u64) {
    let scenario = scenario(DELAYED_FEEDBACK);
    let (mut harness, held) = replayed_with(&scenario, scoped(&scenario, &[OTHER_APP]));
    harness.driver.node = node.map(str::to_owned);
    harness.driver.boot = Some(boot);

    let refused = smol::block_on(harness.driver.call(
        RunSpec {
            name: NAME.to_owned(),
            resume: held["run"].as_str().map(str::to_owned),
            ..RunSpec::default()
        },
        false,
    ));

    assert_eq!(refused, Err(ANOTHER_COMPUTER.to_owned()));
}

#[test]
fn a_resume_naming_other_apps_never_widens_the_runs() {
    let scenario = scenario(DELAYED_FEEDBACK);
    let (harness, held) = replayed_with(&scenario, scoped(&scenario, &[OTHER_APP]));
    harness.desk().observed = 0;
    harness.answer(&scenario.answers);

    let resumed = harness.call(RunSpec {
        name: NAME.to_owned(),
        resume: held["run"].as_str().map(str::to_owned),
        apps: apps(&[MOUSEPAD, OTHER_APP]),
        ..RunSpec::default()
    });

    assert_eq!(resumed["reason"], OUTSIDE_APPS, "{resumed}");
    assert!(harness.desk().inputs.is_empty());
}

#[test]
fn a_paused_run_waits_for_the_user_then_acts() {
    let mut paused = desk(&[EDITOR, SAVED]);
    paused.paused = 2;
    let answers = [
        saving(),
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
fn a_desktop_the_user_holds_is_never_shown_to_the_engine() {
    let mut held = desk(&[EDITOR]);
    held.control = Some(CONTROL);
    held.held = true;
    let harness = harness(held, true, &[], Some(CONTROL));

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["needs"], "user", "{result}");
    assert_eq!(result["reason"], TAKEN_OVER);
    assert!(harness.requests.lock().unwrap().is_empty());
    assert!(harness.desk().inputs.is_empty());
}

#[test]
fn a_run_the_user_ended_from_the_viewer_stops_without_another_input() {
    let mut ended = desk(&[EDITOR, SAVED]);
    ended.looks_before_end = Some(1);
    let answers = [saving()];
    let harness = harness(ended, false, &answers, None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["needs"], "user", "{result}");
    assert_eq!(result["reason"], RUN_ENDED);
    assert_eq!(harness.desk().inputs.len(), 1);
}

#[test]
fn a_run_the_user_takes_while_the_goal_is_judged_does_not_end_done() {
    let mut judged = desk(&[SAVED]);
    judged.control = Some(CONTROL);
    judged.gets_before_hold = Some(GETS_BEFORE_THE_VERDICT);
    let answers = [
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": SURE }),
    ];
    let harness = harness(judged, false, &answers, Some(CONTROL));

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["needs"], "user", "{result}");
    assert_eq!(result["reason"], TAKEN_OVER);
    assert_eq!(harness.requests.lock().unwrap().len(), answers.len());
}

#[test]
fn the_goal_check_judges_the_screen_without_the_steps_so_far() {
    let answers = [
        saving(),
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": 0.5 }),
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": SURE }),
    ];
    let frames = [EDITOR, SAVED, SAVED, SAVED, "typed"];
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
    let mut paused = desk(&[EDITOR]);
    paused.paused = usize::MAX;
    let harness = harness(paused, false, &[], None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["reason"], PAUSED);
    assert!(harness.desk().inputs.is_empty());
    assert!(harness.requests.lock().unwrap().is_empty());
}

#[test]
fn an_input_the_pause_held_back_is_tried_again() {
    let mut held = desk(&[EDITOR, EDITOR, SAVED]);
    held.hold = 1;
    let answers = [
        saving(),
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
    let harness = harness(desk(&[EDITOR]), false, &[], None);

    let result = harness.call(RunSpec {
        max_seconds: Some(0),
        ..spec(BTreeMap::new())
    });

    assert_eq!(result["reason"], TIME_LIMIT);
    assert!(harness.requests.lock().unwrap().is_empty());
}

#[test]
fn a_run_with_nothing_to_spend_writes_no_text() {
    let mut harness = harness(desk(&[EDITOR]), false, &[typing(FIRST_FIELD)], None);
    let writer = Arc::new(Writer::writing(&COMMANDS));
    harness.driver.composer = Arc::clone(&writer) as Arc<dyn Compose>;

    let result = harness.call(RunSpec {
        max_usd: Some(0.0),
        ..spec(BTreeMap::new())
    });

    assert_eq!(result["status"], "limit", "{result}");
    assert_eq!(result["reason"], SPEND_LIMIT);
    assert_eq!(writer.calls.load(Ordering::SeqCst), 0);
    assert!(harness.desk().inputs.is_empty());
}

#[test]
fn a_decision_the_cache_answers_counts_but_costs_nothing() {
    let answers = [
        json!({ "picks": [["operation", "done", 0.9]] }),
        json!({ "met": HALF }),
        json!({ "picks": [["operation", "done", 0.9]] }),
    ];
    let frames = [SAVED; CACHED_RUN_DECISIONS];
    let harness = harness(desk(&frames), false, &answers, None);

    let result = harness.call(RunSpec {
        max_decisions: Some(CACHED_RUN_DECISIONS),
        ..spec(BTreeMap::new())
    });

    let cost = &result["cost"];
    assert_eq!(cost["decisions"], CACHED_RUN_DECISIONS, "{result}");
    assert_eq!(harness.requests.lock().unwrap().len(), answers.len());
    assert_eq!(cost["decision_input_tokens"], answers.len());
}

#[test]
fn what_the_user_steers_with_reaches_the_next_decision() {
    let mut steered = desk(&[EDITOR]);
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
    let mut large = desk(&[EDITOR, SAVED]);
    large.size = LARGE_DESKTOP;
    let answers = [
        clicking(CLICK_SAVE),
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
    let answers = [json!({ "http": 400 }), saving()];
    let harness = harness(desk(&[EDITOR]), true, &answers, None);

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
        role: PASSWORD_ROLE.to_owned(),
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
fn a_field_the_desktop_cannot_tell_apart_takes_no_text_given_for_it() {
    let mut untold = RECORDED.frames["unfocused"].clone();
    untold.elements[0] = ElementReply {
        role: PASSWORD_ROLE.to_owned(),
        field: None,
        ..untold.elements[0].clone()
    };
    let mut locked = desk(&["untold"]);
    locked.frames.insert("untold".to_owned(), untold);
    let harness = harness(locked, false, &[typing(FIRST_FIELD)], None);

    let held = harness.call(spec(BTreeMap::new()));

    assert_eq!(held["needs"], "guidance", "{held}");
    assert_eq!(held["reason"], FIELD_UNTOLD);
    assert!(harness.desk().inputs.is_empty());
}

/// The editor's frame with its first element changed by `change`, shaded `shade`.
fn reshaped(shade: u8, change: impl FnOnce(&mut ElementReply)) -> Frame {
    let mut frame = RECORDED.frames[EDITOR].clone();
    frame.shade = shade;
    change(&mut frame.elements[0]);
    frame
}

fn typing(target: &str) -> Value {
    json!({ "picks": [["operation", "type", SURE], ["type_target", target, SURE]] })
}

fn typed_texts(harness: &Harness) -> Vec<String> {
    sent(harness)
        .iter()
        .filter_map(|input| input["text"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_second_command_typed_into_a_terminal_is_written_anew() {
    let terminal = |shade, shown: &str| {
        reshaped(shade, |element| {
            element.role = TERMINAL_ROLE.to_owned();
            element.states.clear();
            element.text = Some(shown.to_owned());
        })
    };
    let mut shell = desk(&["prompt", "listed"]);
    shell
        .frames
        .insert("prompt".to_owned(), terminal(1, PROMPT));
    shell
        .frames
        .insert("listed".to_owned(), terminal(2, LISTED));
    let mut harness = harness(
        shell,
        false,
        &[typing(FIRST_FIELD), typing(FIRST_FIELD)],
        None,
    );
    let writer = Arc::new(Writer::writing(&COMMANDS));
    harness.driver.composer = Arc::clone(&writer) as Arc<dyn Compose>;

    harness.call(spec(BTreeMap::new()));

    assert_eq!(typed_texts(&harness), COMMANDS);
    assert_eq!(writer.calls.load(Ordering::SeqCst), COMMANDS.len());
}

#[test]
fn text_written_for_a_one_line_field_is_typed_again_only_after_a_refusal() {
    let entry = |shade, shown: Option<&str>| {
        reshaped(shade, |element| {
            element.states.retain(|state| state != MULTI_LINE_STATE);
            element.text = shown.map(str::to_owned);
        })
    };
    let mut form = desk(&["entry", "entry", "filled"]);
    form.frames.insert("entry".to_owned(), entry(1, None));
    form.frames
        .insert("filled".to_owned(), entry(2, Some(COMMANDS[0])));
    form.replies = VecDeque::from([json!({ "result": "stale_before_input" })]);
    let answers = [
        typing(FIRST_FIELD),
        typing(FIRST_FIELD),
        typing(FIRST_FIELD),
    ];
    let mut harness = harness(form, false, &answers, None);
    let writer = Arc::new(Writer::writing(&COMMANDS));
    harness.driver.composer = Arc::clone(&writer) as Arc<dyn Compose>;

    harness.call(spec(BTreeMap::new()));

    assert_eq!(
        typed_texts(&harness),
        [COMMANDS[0], COMMANDS[0], COMMANDS[1]]
    );
    assert_eq!(writer.calls.load(Ordering::SeqCst), COMMANDS.len());
}

#[test]
fn a_key_goes_only_to_an_element_holding_the_focus() {
    let answers = [saving()];
    let harness = harness(desk(&["unfocused"]), false, &answers, None);

    let held = harness.call(spec(BTreeMap::new()));

    assert_eq!(held["reason"], NO_FOCUSED_ELEMENT, "{held}");
    assert!(harness.desk().inputs.is_empty());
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

#[test_case(Some(FIRST_SHOT), Some(KEPT_PNG) ; "unchanged_since_the_kept_one")]
#[test_case(Some(UNKNOWN_SHOT), None ; "unchanged_since_one_the_run_never_saw")]
fn a_screenshot_left_out_as_unchanged_takes_the_png_the_run_kept(
    since: Option<&str>,
    png: Option<&str>,
) {
    let mut run = run();
    let mut first = observation(Vec::new()).screenshot;
    first.screenshot_id = FIRST_SHOT.to_owned();
    first.png = Some(KEPT_PNG.to_owned());
    run.keep_shot(&mut first);
    let mut second = observation(Vec::new()).screenshot;
    second.screenshot_id = SECOND_SHOT.to_owned();
    second.unchanged_since = since.map(str::to_owned);
    let mut third = second.clone();
    third.unchanged_since = Some(SECOND_SHOT.to_owned());

    run.keep_shot(&mut second);
    run.keep_shot(&mut third);

    assert_eq!(second.png.as_deref(), png);
    assert_eq!(third.png.as_deref(), png);
}

#[test]
fn a_step_call_sends_one_input_at_most() {
    let answers = [clicking(CLICK_SAVE)];
    let harness = harness(desk(&[EDITOR, SAVED]), false, &answers, Some(CONTROL));

    let result = smol::block_on(harness.driver.call(spec(BTreeMap::new()), true)).unwrap();

    assert_eq!(result["status"], "stepped", "{result}");
    assert_eq!(harness.desk().inputs.len(), 1);
}

/// What a calibration row answered: which question set, on which screenshot, and for a grid
/// level, the block of cells each level before it narrowed to.
#[derive(Debug, Deserialize)]
struct Calibrated {
    set: Asked,
    screen: String,
    #[serde(default)]
    path: Vec<Vec<usize>>,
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

/// Whether the point `(x, y)` lies in the box `[x, y, width, height]`.
fn lands_in((x, y): (u32, u32), [bx, by, bw, bh]: [u32; 4]) -> bool {
    (bx..bx + bw).contains(&x) && (by..by + bh).contains(&y)
}

/// Whether `row` matches the reference, and how sure the engine was of what it answered. A grid
/// level the step would click on is right only when its click lands on the target, one it would
/// narrow on when the block it narrows to holds part of the target.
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
            let target = truth.target.unwrap();
            let region = row
                .path
                .iter()
                .fold(Region::SCREEN, |region, cells| region.block(cells).unwrap());
            let weights: [f64; ask::CELLS] =
                array::from_fn(|index| p.get(&ask::cell_key(index)).copied().unwrap_or_default());
            if let Some(cells) = grid::sure_block(&weights) {
                let (width, height) = (reference.width, reference.height);
                let block = region.block(&cells).unwrap();
                let clicked = row.path.len() + 1 == MAX_LEVELS || block.clickable(width, height);
                let right = match clicked {
                    true => lands_in(region.aim(&weights, block, width, height), target),
                    false => block.overlaps(target, width, height),
                };
                return (right, cells.iter().map(|index| weights[*index]).sum());
            }
            let expected: Vec<String> = (0..ask::CELLS)
                .filter(|index| {
                    region.cell(*index).is_some_and(|cell| {
                        cell.overlaps(target, reference.width, reference.height)
                    })
                })
                .map(ask::cell_key)
                .collect();
            let right = match expected.is_empty() {
                true => *choice == ask::NONE,
                false => expected.contains(choice),
            };
            (right, p[choice])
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

/// The engine's answer that presses Ctrl+S.
fn saving() -> Value {
    json!({ "picks": [["operation", "save", SURE]] })
}

/// The engine's answer that clicks `target`, as a pick of its target question.
fn clicking([question, element]: [&str; 2]) -> Value {
    json!({ "picks": [["operation", "click", SURE], [question, element, SURE]] })
}

fn resumed(harness: &Harness, once: bool) -> Value {
    let run = harness
        .desk()
        .events
        .iter()
        .find_map(|event| match event {
            RunEvent::Start { run, .. } => Some(run.clone()),
            _ => None,
        })
        .unwrap();
    smol::block_on(harness.driver.call(
        RunSpec {
            name: NAME.to_owned(),
            resume: Some(run),
            guidance: Some(STEER.to_owned()),
            ..RunSpec::default()
        },
        once,
    ))
    .unwrap()
}

#[test_case(true ; "a_step")]
#[test_case(false ; "a_run")]
fn an_input_of_unknown_effect_holds_back_every_later_call_on_the_same_screen(once: bool) {
    let mut unknown = desk(&[EDITOR]);
    unknown.replies = [json!({ "result": "sent_effect_unknown" })].into();
    let harness = harness(unknown, false, &[clicking(CLICK_SAVE)], None);

    let first = smol::block_on(harness.driver.call(spec(BTreeMap::new()), once)).unwrap();
    let later = resumed(&harness, once);

    let outcome = first["steps"][0]["outcome"].as_str().unwrap();
    assert!(outcome.starts_with(EFFECT_UNKNOWN), "{outcome}");
    assert_eq!(later["reason"], EFFECT_UNSEEN, "{later}");
    assert_eq!(harness.desk().inputs.len(), 1);
}

#[test]
fn a_reply_lost_after_the_input_went_out_counts_as_of_unknown_effect() {
    let mut lost = desk(&[EDITOR]);
    lost.replies = [json!({ "error": LOST_REPLY })].into();
    let harness = harness(lost, false, &[clicking(CLICK_SAVE)], None);

    let result = harness.call(spec(BTreeMap::new()));

    let outcome = result["steps"][0]["outcome"].as_str().unwrap();
    assert!(outcome.starts_with(EFFECT_UNKNOWN), "{outcome}");
    assert_eq!(result["reason"], EFFECT_UNSEEN, "{result}");
    assert_eq!(harness.desk().inputs.len(), 1);
}

#[test]
fn an_action_sent_once_on_a_screen_is_not_sent_again_after_another() {
    let mut unchanged = desk(&[EDITOR]);
    unchanged.replies = [
        json!({ "result": "unchanged" }),
        json!({ "result": "unchanged" }),
    ]
    .into();
    let answers = [
        clicking(CLICK_SAVE),
        clicking(CLICK_TEXT),
        clicking(CLICK_SAVE),
        clicking(CLICK_SAVE),
    ];
    let harness = harness(unchanged, false, &answers, None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["reason"], UNCHANGED_LIMIT, "{result}");
    assert_eq!(harness.desk().inputs.len(), 2);
}

#[test]
fn a_ticking_clock_does_not_show_an_input_of_unknown_effect_took() {
    let mut ticking = desk(&["bare", "bare_done"]);
    let [width, height] = RECORDED.shot;
    let (bare, ticked) = (&RECORDED.frames["bare"], &RECORDED.frames["bare_done"]);
    ticking.pngs.insert(
        bare.shade,
        STANDARD.encode(painted_png(width, height, bare.shade, None)),
    );
    ticking.pngs.insert(
        ticked.shade,
        STANDARD.encode(painted_png(width, height, bare.shade, Some(CLOCK_TICK))),
    );
    ticking.replies = [json!({ "sent": 2, "settled": false })].into();
    let answers = [
        json!({ "picks": [["operation", "click", SURE]] }),
        json!({ "picks": [["cell", "c5", SURE]] }),
        json!({ "picks": [["cell", "c5", SURE]] }),
        json!({ "picks": [["cell", "c5", SURE]] }),
    ];
    let harness = harness(ticking, true, &answers, None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["reason"], EFFECT_UNSEEN, "{result}");
    assert_eq!(harness.desk().inputs.len(), 1);
}

#[test]
fn a_screen_whose_marks_failed_is_still_narrowed_on_its_screenshot() {
    let mut unmarked = desk(&["bare", "bare_done"]);
    unmarked.unmarked = true;
    unmarked.replies = [json!({ "sent": 2, "changed": true })].into();
    let answers = [
        json!({ "picks": [["operation", "click", SURE]] }),
        json!({ "picks": [["cell", "c5", SURE]] }),
        json!({ "picks": [["cell", "c5", SURE]] }),
        json!({ "picks": [["cell", "c5", SURE]] }),
    ];
    let harness = harness(unmarked, true, &answers, None);

    let result = harness.call(RunSpec {
        max_steps: Some(1),
        ..spec(BTreeMap::new())
    });

    assert_ne!(result["reason"], SCREEN_ONLY, "{result}");
    assert!(matches!(
        harness.desk().inputs[..],
        [AgentRequest::Click { .. }]
    ));
    assert_eq!(
        harness.requests.lock().unwrap()[0].images[0].id,
        SCREEN_IMAGE
    );
}

#[test]
fn the_goal_check_sees_the_screenshot_of_a_screen_that_lists_elements() {
    let answers = [
        json!({ "picks": [["operation", "done", SURE]] }),
        json!({ "met": SURE }),
    ];
    let harness = harness(desk(&[SAVED]), true, &answers, None);

    let result = harness.call(spec(BTreeMap::new()));

    assert_eq!(result["status"], "done", "{result}");
    let requests = harness.requests.lock().unwrap();
    let check = requests
        .iter()
        .find(|request| request.questions.contains_key(ask::GOAL_MET))
        .unwrap();
    let images: Vec<&str> = check.images.iter().map(|image| image.id.as_str()).collect();
    assert_eq!(images, [SCREEN_IMAGE]);
}

#[test]
fn a_call_cancelled_while_its_input_goes_out_leaves_the_run_holding_input_back() {
    let (stalled, input_went_out) = flume::bounded(1);
    let mut stalling = desk(&[EDITOR]);
    stalling.stalled = Some(stalled);
    let harness = harness(stalling, false, &[clicking(CLICK_SAVE)], None);

    let cancelled = future::block_on(future::or(
        async {
            harness
                .driver
                .call(spec(BTreeMap::new()), false)
                .await
                .unwrap();
            false
        },
        async { input_went_out.recv_async().await.is_ok() },
    ));
    let resumed = resumed(&harness, false);

    assert!(cancelled);
    assert_eq!(resumed["reason"], EFFECT_UNSEEN, "{resumed}");
    assert_eq!(harness.desk().inputs.len(), 1);
}
