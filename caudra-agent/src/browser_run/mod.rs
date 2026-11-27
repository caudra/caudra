//! `browser.run` and `browser.step`: the decision engine drives the built-in browser toward a
//! goal, one observed step at a time. Each step asks one decision request for the next action and
//! its target, a side model writes the text a field needs when the caller gave none, and a run
//! that cannot go on is held, so the caller can resume it with the text or guidance it lacked.

mod ask;
mod compose;
mod drive;
mod table;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use caudra_browser::agent::{AGENT_PROTOCOL_VERSION, AgentCall, AgentRequest};
use caudra_browser::codrive::RunEvent;
use caudra_browser::observe::Op;
use caudra_config::browser::BrowserDriver;
use caudra_storage::id::BrowserRunId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::decisions::{DecisionFeature, Decisions};
use crate::tools::native::browser::BrowserReach;

pub(crate) use compose::{Compose, Composed, SideComposer};

/// The least probability an action needs before the driver takes it. Calibrated on a form against
/// an OpenAI-protocol decision model: right actions scored 0.73 to 0.88 jointly over operation and
/// target, wrong ones 0.15 at most.
pub(crate) const ACT_CONFIDENCE: f64 = 0.7;
/// Below this the driver asks for guidance; between it and [`ACT_CONFIDENCE`] it compares the
/// likeliest actions in a second request.
pub(crate) const DISAMBIGUATE_CONFIDENCE: f64 = 0.6;
const DEFAULT_MAX_STEPS: usize = 60;
const DEFAULT_MAX_DECISIONS: usize = 120;
/// Runs one process keeps for resuming, the oldest dropped first.
const MAX_HELD_RUNS: usize = 32;
pub(crate) const GOAL_REQUIRED: &str = "a run needs a `goal`, or `resume` with a run id";
pub(crate) const NO_ENGINE: &str =
    "driver `decisions` needs an active decision endpoint with the `browser` feature on";
pub(crate) const UNKNOWN_RUN: &str =
    "no run with that id is waiting in this session; it finished, is running, or was dropped";
pub(crate) const NOT_WAITING_FOR_TEXT: &str =
    "the run is not waiting for text; pass `inputs` or `guidance` instead";
/// Where typed text came from when no input held it.
const COMPOSED: &str = "composed";
const GIVEN: &str = "given";

/// Whether the decision engine also sees the page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Images {
    /// When the endpoint takes images.
    #[default]
    Auto,
    Off,
}

/// What a `browser.run` or `browser.step` call asks.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunSpec {
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub tab: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub incognito: bool,
    #[serde(default)]
    pub driver: Option<BrowserDriver>,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub max_decisions: Option<usize>,
    #[serde(default)]
    pub allowed_origins: Option<Vec<String>>,
    #[serde(default)]
    pub images: Option<Images>,
    #[serde(default)]
    pub resume: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub guidance: Option<String>,
}

/// One run: what it is after, what it was given, and what it did.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub goal: String,
    pub guidance: Vec<String>,
    pub inputs: BTreeMap<String, String>,
    pub steps: Vec<Step>,
    tab: Option<String>,
    max_steps: usize,
    max_decisions: usize,
    allowed_origins: Option<Vec<String>>,
    images: Images,
    /// The endpoint refused this run's images once, so it gets text only.
    text_only: bool,
    /// Text for fields by their context: what the caller resumed with, and what the side model
    /// wrote.
    texts: HashMap<String, (String, &'static str)>,
    /// The field the run stopped for text on.
    pending: Option<String>,
    cost: Cost,
}

impl Run {
    fn new(goal: String, spec: &RunSpec) -> Self {
        Self {
            goal,
            guidance: spec.guidance.iter().cloned().collect(),
            inputs: spec.inputs.clone(),
            steps: Vec::new(),
            tab: spec.tab.clone(),
            max_steps: spec.max_steps.unwrap_or(DEFAULT_MAX_STEPS),
            max_decisions: spec.max_decisions.unwrap_or(DEFAULT_MAX_DECISIONS),
            allowed_origins: spec.allowed_origins.clone(),
            images: spec.images.unwrap_or_default(),
            text_only: false,
            texts: HashMap::new(),
            pending: None,
            cost: Cost::default(),
        }
    }

    /// Takes what a resuming call adds: text for the field it stopped on, more inputs, guidance,
    /// and new caps.
    fn resume(&mut self, spec: RunSpec) -> Result<(), &'static str> {
        if let Some(text) = spec.text {
            let field = self.pending.take().ok_or(NOT_WAITING_FOR_TEXT)?;
            self.texts.insert(field, (text, GIVEN));
        }
        self.inputs.extend(spec.inputs);
        self.guidance.extend(spec.guidance);
        if let Some(max_steps) = spec.max_steps {
            self.max_steps = max_steps;
        }
        if let Some(max_decisions) = spec.max_decisions {
            self.max_decisions = max_decisions;
        }
        if let Some(images) = spec.images {
            self.images = images;
        }
        if spec.tab.is_some() {
            self.tab = spec.tab;
        }
        Ok(())
    }
}

/// One action the driver took, as the result and the next decision read it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Step {
    pub n: usize,
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Where typed text came from (an input's id, `composed` or `given`), never the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p: Option<f64>,
    pub outcome: String,
}

/// What a run spent.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(crate) struct Cost {
    pub decisions: usize,
    pub decision_input_tokens: u64,
    pub decision_output_tokens: u64,
    pub text_calls: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_usd: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Done,
    Blocked,
    Needs,
    Agent,
    Limit,
    /// `browser.step` took its one action.
    Stepped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Need {
    Text,
    Guidance,
    User,
}

/// How one call of a run ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Ending {
    pub status: Status,
    pub need: Option<Need>,
    pub reason: Option<String>,
    pub field: Option<Value>,
    pub observation: Option<Value>,
}

impl Ending {
    fn of(status: Status, reason: Option<String>) -> Self {
        Self {
            status,
            need: None,
            reason,
            field: None,
            observation: None,
        }
    }

    fn done() -> Self {
        Self::of(Status::Done, None)
    }

    fn stepped() -> Self {
        Self::of(Status::Stepped, None)
    }

    fn blocked(reason: impl Into<String>) -> Self {
        Self::of(Status::Blocked, Some(reason.into()))
    }

    fn limit(reason: &str) -> Self {
        Self::of(Status::Limit, Some(reason.to_owned()))
    }

    fn needs(need: Need, reason: impl Into<String>) -> Self {
        Self {
            need: Some(need),
            ..Self::of(Status::Needs, Some(reason.into()))
        }
    }

    fn agent(observation: Value, reason: Option<String>) -> Self {
        Self {
            observation: Some(observation),
            ..Self::of(Status::Agent, reason)
        }
    }
}

/// Who drives this call.
enum Mode {
    Engine(Decisions),
    Agent,
}

/// `asked`, else `configured`; `auto` takes the engine when one is active for the browser.
fn resolve(
    asked: Option<BrowserDriver>,
    configured: BrowserDriver,
    decisions: Option<&Decisions>,
) -> Result<Mode, &'static str> {
    let ready = decisions
        .filter(|decisions| {
            decisions.endpoint().is_some() && decisions.enabled(&DecisionFeature::Browser)
        })
        .cloned();
    match (asked.unwrap_or(configured), ready) {
        (BrowserDriver::Agent, _) | (BrowserDriver::Auto, None) => Ok(Mode::Agent),
        (BrowserDriver::Decisions | BrowserDriver::Auto, Some(decisions)) => {
            Ok(Mode::Engine(decisions))
        }
        (BrowserDriver::Decisions, None) => Err(NO_ENGINE),
    }
}

struct Held {
    session: Option<String>,
    run: Run,
}

static HELD: LazyLock<Mutex<BTreeMap<BrowserRunId, Held>>> = LazyLock::new(Mutex::default);

fn held() -> std::sync::MutexGuard<'static, BTreeMap<BrowserRunId, Held>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hold(id: BrowserRunId, session: Option<String>, run: Run) {
    let mut runs = held();
    runs.insert(id, Held { session, run });
    while runs.len() > MAX_HELD_RUNS {
        runs.pop_first();
    }
}

/// The held run `id` of `session`, which no other call may resume until it is held again.
fn take(id: &str, session: Option<&str>) -> Result<(BrowserRunId, Run), &'static str> {
    let id: BrowserRunId = id.parse().map_err(|_| UNKNOWN_RUN)?;
    let mut runs = held();
    match runs.get(&id) {
        Some(held) if held.session.as_deref() == session => {
            runs.remove(&id).map(|held| (id, held.run)).ok_or(UNKNOWN_RUN)
        }
        _ => Err(UNKNOWN_RUN),
    }
}

/// How a run waits while the user holds it back, which a test makes instant.
#[async_trait]
pub(crate) trait Clock: Send + Sync {
    async fn sleep(&self, duration: Duration);
}

pub(crate) struct Sleep;

#[async_trait]
impl Clock for Sleep {
    async fn sleep(&self, duration: Duration) {
        smol::Timer::after(duration).await;
    }
}

/// What a run reaches the world through.
pub(crate) struct Driver {
    pub reach: Arc<dyn BrowserReach>,
    /// The project directory, which picks the project's browser.
    pub directory: PathBuf,
    pub decisions: Option<Decisions>,
    pub composer: Arc<dyn Compose>,
    /// Told a line for each step as it goes.
    pub progress: Box<dyn Fn(String) + Send + Sync>,
    pub configured: BrowserDriver,
    pub session: Option<String>,
    pub clock: Arc<dyn Clock>,
}

impl Driver {
    /// Runs or resumes a run, taking one action at most when `once`, and answers with its result.
    pub(crate) async fn call(&self, spec: RunSpec, once: bool) -> Result<Value, String> {
        let mode = resolve(spec.driver, self.configured, self.decisions.as_ref())?;
        let (id, mut run) = match spec.resume.clone() {
            Some(id) => {
                let (id, mut run) = take(&id, self.session.as_deref())?;
                if let Err(refusal) = run.resume(spec) {
                    hold(id, self.session.clone(), run);
                    return Err(refusal.to_owned());
                }
                (id, run)
            }
            None => {
                let goal = spec
                    .goal
                    .clone()
                    .filter(|goal| !goal.trim().is_empty())
                    .ok_or(GOAL_REQUIRED)?;
                let mut run = Run::new(goal, &spec);
                if let Some(url) = spec.url.clone() {
                    run.tab = Some(self.open(url, &spec).await?);
                }
                (BrowserRunId::generate(), run)
            }
        };
        let first = run.steps.len();
        let ending = match mode {
            Mode::Agent => self.hand_back(&mut run, None).await,
            Mode::Engine(decisions) => match self.start(&id, &mut run).await {
                Ok(()) => {
                    let ending = drive::Drive::new(self, &decisions, &mut run, once).go().await;
                    self.end(&run, &ending).await;
                    ending
                }
                Err(error) => Ending::blocked(error),
            },
        };
        let value = result(&id, &run, first, &ending);
        if ending.status != Status::Done {
            hold(id, self.session.clone(), run);
        }
        Ok(value)
    }

    async fn ask(&self, request: AgentRequest) -> Result<Value, String> {
        let call = AgentCall {
            version: AGENT_PROTOCOL_VERSION,
            directory: self.directory.clone(),
            request,
        };
        self.reach.call(call).await.into()
    }

    /// Marks the run's tab driven by run `id`, which the agent controls from then on.
    async fn start(&self, id: &BrowserRunId, run: &mut Run) -> Result<(), String> {
        let started = self
            .ask(AgentRequest::Drive {
                tab: run.tab.clone(),
                event: RunEvent::Start {
                    run: id.to_string(),
                    goal: run.goal.clone(),
                    session: self.session.clone(),
                },
            })
            .await?;
        if let Some(tab) = started["tab"].as_str() {
            run.tab = Some(tab.to_owned());
        }
        Ok(())
    }

    /// Leaves the run's tab waiting for the user when the run stopped for them, else undriven.
    async fn end(&self, run: &Run, ending: &Ending) {
        let waiting = ending
            .reason
            .clone()
            .filter(|_| ending.need == Some(Need::User));
        let ended = self
            .ask(AgentRequest::Drive {
                tab: run.tab.clone(),
                event: RunEvent::End { waiting },
            })
            .await;
        if let Err(error) = ended {
            tracing::warn!(%error, "a run's tab was not told the run ended");
        }
    }

    /// Opens `url` in the run's tab when the call named one, else in a new tab, and answers with
    /// the tab.
    async fn open(&self, url: String, spec: &RunSpec) -> Result<String, String> {
        let request = match &spec.tab {
            Some(tab) => AgentRequest::Navigate {
                tab: Some(tab.clone()),
                url,
            },
            None => AgentRequest::Open {
                url,
                profile: spec.profile.clone(),
                incognito: spec.incognito,
            },
        };
        let opened = self.ask(request).await?;
        Ok(opened["tab"].as_str().unwrap_or_default().to_owned())
    }

    /// The page as it is, for the calling agent to drive.
    async fn hand_back(&self, run: &mut Run, reason: Option<String>) -> Ending {
        let request = AgentRequest::Observe {
            tab: run.tab.clone(),
            marks: false,
            crops: Vec::new(),
        };
        match self.ask(request).await {
            Ok(observation) => {
                if let Some(tab) = observation["tab"].as_str() {
                    run.tab = Some(tab.to_owned());
                }
                Ending::agent(observation, reason)
            }
            Err(error) => Ending::blocked(error),
        }
    }
}

fn result(id: &BrowserRunId, run: &Run, first: usize, ending: &Ending) -> Value {
    let mut value = json!({
        "status": ending.status,
        "run": id.to_string(),
        "tab": run.tab,
        "steps": run.steps[first..],
        "cost": run.cost,
        "untrusted": true,
    });
    let extra = [
        ("needs", ending.need.map(|need| json!(need))),
        ("reason", ending.reason.as_ref().map(|reason| json!(reason))),
        ("field", ending.field.clone()),
        ("observation", ending.observation.clone()),
    ];
    for (key, extra) in extra {
        if let Some(extra) = extra {
            value[key] = extra;
        }
    }
    value
}

/// The name an op goes by in a decision and a step.
pub(crate) fn op_name(op: Op) -> &'static str {
    match op {
        Op::Click => "click",
        Op::Type => "type",
        Op::Select => "select",
        Op::Press => "press",
        Op::ScrollUp => "scroll_up",
        Op::ScrollDown => "scroll_down",
        Op::Wait => "wait",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use caudra_browser::observe::{Element, LeftOut, Observation, Viewport};

    use super::*;

    pub(crate) const GOAL: &str = "Sign up for the newsletter";
    pub(crate) const PAGE_URL: &str = "https://shop.example/signup";
    pub(crate) const TAB: &str = "T1";

    pub(crate) fn element(id: &str, role: &str, label: &str, ops: &[Op]) -> Element {
        Element {
            id: id.to_owned(),
            guard: format!("g-{id}"),
            role: role.to_owned(),
            label: label.to_owned(),
            value: None,
            sensitive: false,
            filled: None,
            checked: None,
            expanded: None,
            selected: None,
            disabled: false,
            ops: ops.to_vec(),
            bbox: [0, 0, 10, 10],
            in_viewport: true,
            nearby: String::new(),
            options: Vec::new(),
            options_total: None,
        }
    }

    pub(crate) fn observation() -> Observation {
        Observation {
            tab: TAB.to_owned(),
            url: PAGE_URL.to_owned(),
            title: "Sign up".to_owned(),
            page_key: "k1".to_owned(),
            viewport: Viewport {
                width: 800,
                height: 600,
                page_height: 600,
                ..Viewport::default()
            },
            elements: Vec::new(),
            text: String::new(),
            left_out: LeftOut::default(),
            challenge: None,
            dialog: None,
            marks: None,
            crops: Vec::new(),
            run: None,
            untrusted: true,
        }
    }

    pub(crate) fn run() -> Run {
        Run::new(GOAL.to_owned(), &RunSpec::default())
    }
}
