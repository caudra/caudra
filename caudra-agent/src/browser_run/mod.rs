//! `browser.run` and `browser.step`: the decision engine drives the built-in browser toward a
//! goal, one observed step at a time. Each step asks one decision request for the next action and
//! its target, a side model writes the text a field needs when the caller gave none, and a run
//! that cannot go on is held, so the caller can resume it with the text or guidance it lacked.

mod ask;
mod compose;
mod drive;
mod table;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use caudra_browser::agent::{AGENT_PROTOCOL_VERSION, AgentCall, AgentError, AgentRequest};
use caudra_browser::codrive::RunEvent;
use caudra_browser::hold::{HandBack, HandBackState, Held};
use caudra_browser::names::MAX_NAME;
use caudra_browser::observe::Op;
use caudra_config::browser::BrowserDriver;
use caudra_storage::DescriptiveIdCandidates;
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
/// Runs one process keeps for resuming, the one used longest ago dropped first.
const MAX_HELD_RUNS: usize = 32;
/// Runs one session keeps for resuming, within [`MAX_HELD_RUNS`].
const MAX_SESSION_HELD_RUNS: usize = 8;
const MAX_INPUTS: usize = 32;
const MAX_INPUT_NAME_CHARS: usize = 64;
pub(crate) const GOAL_REQUIRED: &str = "a run needs a `goal`, or `resume` with a run id";
pub(crate) const NO_ENGINE: &str =
    "driver `decisions` needs an active decision endpoint with the `browser` feature on";
pub(crate) const UNKNOWN_RUN: &str =
    "no run with that id is waiting in this session; it finished, is running, or was dropped";
const RUN_ID_SHAPE: &str = "run ids look like brn_sign-in-staging, the `run` of a result";
const RUNS_EXHAUSTED: &str = "this process started too many runs toward that goal; reword it";
/// What a run is called when its goal spells no id.
const RUN_LABEL: &str = "run";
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

/// A field where a run met it: the tab, origin and document, and the element there. `key` tells
/// the same field apart on a page that changed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Field {
    tab: String,
    origin: String,
    page: String,
    element: String,
    key: String,
}

/// One run: what it is after, what it was given, and what it did.
#[derive(Debug, Clone, Default)]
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
    /// What the side model wrote for fields, by their key.
    composed: HashMap<String, String>,
    /// The field the run stopped for text on.
    pending: Option<Field>,
    /// The text the caller resumed with, which only the field it stopped on takes, once.
    supplied: Option<(Field, String)>,
    /// Inputs typed into password or one-time code fields, which no other field may take.
    secret_inputs: BTreeSet<String>,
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
            ..Self::default()
        }
    }

    /// Takes what a resuming call adds: text for the field it stopped on, more inputs, guidance,
    /// and new caps.
    fn resume(&mut self, spec: RunSpec) -> Result<(), String> {
        let added = spec
            .inputs
            .keys()
            .filter(|name| !self.inputs.contains_key(*name));
        bounded(&spec.inputs, self.inputs.len() + added.count())?;
        if let Some(text) = spec.text {
            let field = self.pending.take().ok_or(NOT_WAITING_FOR_TEXT.to_owned())?;
            self.supplied = Some((field, text));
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

/// Refuses `inputs` that would make a run hold more than `total` inputs or a name too long to list.
fn bounded(inputs: &BTreeMap<String, String>, total: usize) -> Result<(), String> {
    let long = |name: &String| name.chars().count() > MAX_INPUT_NAME_CHARS;
    match total > MAX_INPUTS || inputs.keys().any(long) {
        true => Err(too_many_inputs()),
        false => Ok(()),
    }
}

fn too_many_inputs() -> String {
    format!(
        "a run takes at most {MAX_INPUTS} inputs, each named in at most {MAX_INPUT_NAME_CHARS} characters"
    )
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
    /// The user holds the run's tab, and the session waits for them to hand it back.
    Waiting,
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
    /// The tab goes to the user, whose hand-back the session waits for.
    pub handoff: bool,
    /// The user took the run's tab over, and the session waits for them to hand it back.
    pub held: Option<Held>,
}

impl Ending {
    fn of(status: Status, reason: Option<String>) -> Self {
        Self {
            status,
            need: None,
            reason,
            field: None,
            observation: None,
            handoff: false,
            held: None,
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

    /// Hands the tab to the user and waits for them to hand it back.
    fn handoff(reason: &str) -> Self {
        Self {
            status: Status::Waiting,
            handoff: true,
            ..Self::needs(Need::User, reason)
        }
    }

    /// Waits for the user, who took tab `held` over, to hand it back.
    fn taken(held: Held) -> Self {
        Self {
            status: Status::Waiting,
            held: Some(held),
            ..Self::needs(Need::User, drive::TAKEN_OVER)
        }
    }

    /// How a refused call ends the run: waiting for the user when they took the tab over.
    fn refused(error: AgentError) -> Self {
        match error {
            AgentError::Held(held) => Self::taken(held),
            AgentError::Refused(message) => Self::blocked(message),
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

struct HeldRun {
    session: String,
    run: Run,
    /// When the run was last held, in holds of this process.
    used: u64,
}

#[derive(Default)]
struct Holds {
    runs: BTreeMap<BrowserRunId, HeldRun>,
    holds: u64,
    /// Every id a run of this process went by, so none goes to another run while it runs.
    minted: HashSet<BrowserRunId>,
}

impl Holds {
    /// Drops the run used longest ago of those `of` picks.
    fn evict(&mut self, of: impl Fn(&HeldRun) -> bool) {
        let oldest = self
            .runs
            .iter()
            .filter(|(_, held)| of(held))
            .min_by_key(|(_, held)| held.used)
            .map(|(id, _)| id.clone());
        if let Some(id) = oldest {
            self.runs.remove(&id);
        }
    }
}

static HELD: LazyLock<Mutex<Holds>> = LazyLock::new(Mutex::default);

fn held() -> MutexGuard<'static, Holds> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps run `id` for `session` to resume. A run of no session is never kept, since no call could
/// prove it may resume it.
fn hold(id: BrowserRunId, session: Option<String>, run: Run) {
    let Some(session) = session else {
        return;
    };
    let mut holds = held();
    holds.holds += 1;
    let used = holds.holds;
    holds.runs.insert(
        id,
        HeldRun {
            session: session.clone(),
            run,
            used,
        },
    );
    while holds
        .runs
        .values()
        .filter(|held| held.session == session)
        .count()
        > MAX_SESSION_HELD_RUNS
    {
        holds.evict(|held| held.session == session);
    }
    while holds.runs.len() > MAX_HELD_RUNS {
        holds.evict(|_| true);
    }
}

/// An id no run of this process went by, spelled after `goal` the way tab names are, such as
/// `brn_sign-in-staging`.
fn mint(goal: &str) -> Result<BrowserRunId, &'static str> {
    let mut holds = held();
    let id = DescriptiveIdCandidates::short(goal, MAX_NAME)
        .unwrap_or_else(|| DescriptiveIdCandidates::new(RUN_LABEL, RUN_LABEL))
        .filter_map(|body| BrowserRunId::from_body(&body).ok())
        .find(|id| !holds.minted.contains(id))
        .ok_or(RUNS_EXHAUSTED)?;
    holds.minted.insert(id.clone());
    Ok(id)
}

/// The held run `id` of `session`, which no other call may resume until it is held again.
fn take(id: &str, session: Option<&str>) -> Result<(BrowserRunId, Run), String> {
    let id: BrowserRunId = id
        .parse()
        .map_err(|error| format!("{error}; {RUN_ID_SHAPE}"))?;
    let mut holds = held();
    match holds.runs.get(&id) {
        Some(held) if Some(held.session.as_str()) == session => holds
            .runs
            .remove(&id)
            .map(|held| (id, held.run))
            .ok_or_else(|| UNKNOWN_RUN.to_owned()),
        _ => Err(UNKNOWN_RUN.to_owned()),
    }
}

/// A run one call holds while it works on it. Dropped before [`Lease::release`], as when the
/// call is cancelled, it ends the run's drive of its tab and holds the run for resuming again.
struct Lease<'a> {
    driver: &'a Driver,
    id: BrowserRunId,
    run: &'a mut Run,
    /// The run may drive its tab.
    driving: bool,
    released: bool,
}

impl Lease<'_> {
    fn release(mut self) {
        self.released = true;
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let run = std::mem::take(self.run);
        if self.driving {
            let ended = self
                .driver
                .reach
                .call(self.driver.agent_call(AgentRequest::Drive {
                    tab: run.tab.clone(),
                    event: RunEvent::End {
                        run: self.id.to_string(),
                        waiting: None,
                    },
                }));
            smol::spawn(ended).detach();
        }
        hold(self.id.clone(), self.driver.session.clone(), run);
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
    pub(crate) async fn call(&self, spec: RunSpec, once: bool) -> Result<Value, AgentError> {
        let mode = resolve(spec.driver, self.configured, self.decisions.as_ref())?;
        let (id, mut run) = match spec.resume.clone() {
            Some(id) => {
                let (id, mut run) = take(&id, self.session.as_deref())?;
                if let Err(refusal) = run.resume(spec) {
                    hold(id, self.session.clone(), run);
                    return Err(refusal.into());
                }
                (id, run)
            }
            None => {
                let goal = spec
                    .goal
                    .clone()
                    .filter(|goal| !goal.trim().is_empty())
                    .ok_or(GOAL_REQUIRED)?;
                bounded(&spec.inputs, spec.inputs.len())?;
                let id = mint(&goal)?;
                let mut run = Run::new(goal, &spec);
                if let Some(url) = spec.url.clone() {
                    run.tab = Some(self.open(url, &spec).await?);
                }
                (id, run)
            }
        };
        let first = run.steps.len();
        let mut lease = Lease {
            driver: self,
            id: id.clone(),
            run: &mut run,
            driving: false,
            released: false,
        };
        let ending = match mode {
            Mode::Agent => self.hand_back(lease.run, None).await,
            Mode::Engine(decisions) => {
                lease.driving = true;
                match self.start(&id, lease.run).await {
                    Ok(()) => {
                        let mut ending = drive::Drive::new(self, &decisions, &id, lease.run, once)
                            .go()
                            .await;
                        self.end(&id, lease.run, &mut ending).await;
                        ending
                    }
                    Err(error) => Ending::refused(error),
                }
            }
        };
        if let Some(held) = &ending.held {
            lease.run.tab = Some(held.tab.clone());
        }
        lease.release();
        let value = result(&id, &run, first, &ending);
        if ending.status != Status::Done {
            hold(id, self.session.clone(), run);
        }
        Ok(value)
    }

    async fn ask(&self, request: AgentRequest) -> Result<Value, AgentError> {
        self.reach.call(self.agent_call(request)).await.into()
    }

    fn agent_call(&self, request: AgentRequest) -> AgentCall {
        AgentCall {
            version: AGENT_PROTOCOL_VERSION,
            directory: self.directory.clone(),
            session: self.session.clone(),
            request,
        }
    }

    /// Marks the run's tab driven by run `id`, which the agent controls from then on.
    async fn start(&self, id: &BrowserRunId, run: &mut Run) -> Result<(), AgentError> {
        let started = self
            .ask(AgentRequest::Drive {
                tab: run.tab.clone(),
                event: RunEvent::Start {
                    run: id.to_string(),
                    goal: run.goal.clone(),
                },
            })
            .await?;
        if let Some(tab) = started["tab"].as_str() {
            run.tab = Some(tab.to_owned());
        }
        Ok(())
    }

    /// Hands the run's tab to the user when the run stopped for them to act on it, the ending
    /// then naming the hold the session waits for, else leaves it waiting for them when the run
    /// stopped for them otherwise, else undriven.
    async fn end(&self, id: &BrowserRunId, run: &Run, ending: &mut Ending) {
        if ending.handoff
            && let Some(reason) = ending.reason.clone()
        {
            let handed = self
                .ask(AgentRequest::Handoff {
                    tab: run.tab.clone(),
                    reason: reason.clone(),
                })
                .await
                .and_then(|answer| {
                    serde_json::from_value::<HandBack>(answer)
                        .map_err(|error| AgentError::Refused(error.to_string()))
                });
            match handed {
                Ok(HandBack {
                    tab,
                    hold: Some(hold),
                    state: HandBackState::Waiting,
                    ..
                }) => ending.held = Some(Held { tab, hold }),
                Ok(_) => *ending = Ending::needs(Need::User, reason),
                Err(error) => {
                    tracing::warn!(%error, run = %id, "a run's tab was not handed to the user");
                    *ending = Ending::blocked(error.to_string());
                }
            }
        }
        let waiting = ending.reason.clone().filter(|_| {
            ending.need == Some(Need::User) && !ending.handoff && ending.held.is_none()
        });
        let ended = self
            .ask(AgentRequest::Drive {
                tab: run.tab.clone(),
                event: RunEvent::End {
                    run: id.to_string(),
                    waiting,
                },
            })
            .await;
        if let Err(error) = ended {
            tracing::warn!(%error, "a run's tab was not told the run ended");
        }
    }

    /// Opens `url` in the run's tab when the call named one, else in a new tab named after the
    /// goal, and answers with the tab.
    async fn open(&self, url: String, spec: &RunSpec) -> Result<String, AgentError> {
        let request = match &spec.tab {
            Some(tab) => AgentRequest::Navigate {
                tab: Some(tab.clone()),
                url,
                wait_for: None,
            },
            None => AgentRequest::Open {
                url,
                profile: spec.profile.clone(),
                incognito: spec.incognito,
                name: spec.goal.clone(),
                wait_for: None,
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
            run: None,
        };
        match self.ask(request).await {
            Ok(observation) => {
                if let Some(tab) = observation["tab"].as_str() {
                    run.tab = Some(tab.to_owned());
                }
                Ending::agent(observation, reason)
            }
            Err(error) => Ending::refused(error),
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
        ("hold", ending.held.as_ref().map(|held| json!(held.hold))),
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
    use test_case::test_case;

    use super::*;

    pub(crate) const GOAL: &str = "Sign up for the newsletter";
    pub(crate) const PAGE_URL: &str = "https://shop.example/signup";
    pub(crate) const TAB: &str = "T1";
    const QUOTA_GOAL: &str = "Fill the quota form";
    const STAGING_GOAL: &str = "Sign in to staging, then open the dashboard";
    const STAGING_BODY: &str = "sign-in-staging-open";
    const STAGING_RUN: &str = "brn_sign-in-staging-open";
    const UNSPELLABLE_GOAL: &str = "東京";
    const UNSPELLED_RUN: &str = "brn_run";
    const SESSION: &str = "shapes";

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

    #[test]
    fn a_session_keeps_the_runs_it_used_last() {
        let session = Some("quota".to_owned());
        let ids: Vec<BrowserRunId> = (0..=MAX_SESSION_HELD_RUNS)
            .map(|_| mint(QUOTA_GOAL).unwrap())
            .collect();
        for id in &ids[..MAX_SESSION_HELD_RUNS] {
            hold(id.clone(), session.clone(), run());
        }
        let (first, taken) = take(ids[0].as_str(), session.as_deref()).unwrap();
        hold(first, session.clone(), taken);

        hold(ids[MAX_SESSION_HELD_RUNS].clone(), session.clone(), run());

        let kept = |id: &BrowserRunId| take(id.as_str(), session.as_deref()).err();
        assert_eq!(kept(&ids[0]), None);
        assert_eq!(kept(&ids[1]).as_deref(), Some(UNKNOWN_RUN));
        assert_eq!(kept(&ids[MAX_SESSION_HELD_RUNS]), None);
    }

    #[test]
    fn a_run_of_no_session_is_never_kept() {
        let id = mint(GOAL).unwrap();

        hold(id.clone(), None, run());

        assert_eq!(take(id.as_str(), None).err().as_deref(), Some(UNKNOWN_RUN));
    }

    #[test]
    fn a_run_is_named_after_its_goal_and_never_shares_an_id() {
        let names: Vec<String> = [STAGING_GOAL, STAGING_GOAL, UNSPELLABLE_GOAL]
            .into_iter()
            .map(|goal| mint(goal).unwrap().into_string())
            .collect();

        assert_eq!(names[0], STAGING_RUN);
        assert_eq!(names[1], format!("{STAGING_RUN}-2"));
        assert!(names[2].starts_with(UNSPELLED_RUN), "{}", names[2]);
    }

    #[test_case(STAGING_BODY ; "bare")]
    #[test_case("tab_sign-in-staging" ; "foreign_prefix")]
    fn a_run_id_of_another_shape_is_refused_with_the_shape_it_takes(id: &str) {
        let refusal = take(id, Some(SESSION)).err().unwrap();

        assert!(refusal.ends_with(RUN_ID_SHAPE), "{refusal}");
    }
}
