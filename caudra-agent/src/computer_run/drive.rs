//! One call of a run: observe, decide, act, until the goal is met or the run must stop. A step
//! sends one input at most, never the same one again on a screen that has not changed since,
//! and none at all after an input whose effect is unknown until the screen changes.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::codrive::{Likely, MAX_LIKELY, RunEvent, RunStep, StepStatus};
use caudra_browser::marks::JPEG;
use caudra_decision::{DecisionError, DecisionImage, DecisionResponse, QuestionSet};
use caudra_storage::id::ComputerRunId;
use serde_json::{Value, json};

use super::ask::{self, Action, Op, Plan, Target, ValueFrom};
use super::grid::{self, LEVELS, Region};
use super::table::{self, Asking};
use super::{Driver, Ending, Run};
use crate::decisions::{DecisionContext, DecisionFeature, Decisions};
use crate::engine_run::{
    self, ACT_CONFIDENCE, COMPOSED, Composed, GIVEN, Images, Need, Step, choice, clip, input_id,
};
use crate::tools::native::computer::wire::{
    ActReply, ActResult, AgentRequest, ElementOp, ElementReply, FOCUSED_STATE, InputReply,
    ObserveReply, PointerButton, RUN_PAUSED,
};

const STATE_FIELD: &str = "computer";
const SCREEN_IMAGE: &str = "screen";
const CONTROL_FIELD: &str = "control";
const BAD_REQUEST: u16 = 400;
/// Actions in a row the desktop may refuse as stale before the run gives up.
const MAX_STALE_RETRIES: usize = 3;
/// Actions in a row the desktop may refuse otherwise.
const MAX_FAILED_ACTIONS: usize = 3;
/// Actions in a row the user's pause may hold back once the run saw it lifted.
const MAX_HELD_ACTIONS: usize = 10;
/// How long one call of a run waits in all for the user to resume it before it stops for them.
pub(super) const HOLD_WAIT: Duration = Duration::from_secs(30);
/// How often a held run looks again.
pub(super) const HOLD_POLL: Duration = Duration::from_millis(250);
/// How long a run first waits for a screen to change, doubling each time it has not, up to
/// [`LONGEST_SETTLE`].
const FIRST_SETTLE: Duration = Duration::from_millis(500);
const LONGEST_SETTLE: Duration = Duration::from_secs(4);
/// The side of the box viewers draw around a step's target, in desktop pixels.
const TARGET_SIDE: u32 = 32;
const STEP_LABEL_CHARS: usize = 60;
const FIELD_CHARS: usize = 200;
const ERROR_CHARS: usize = 200;
const QUOTE_CHARS: usize = 200;
/// The role the image's helper gives a password field, whose text never shows.
const PASSWORD_ROLE: &str = "password text";
const DONE_OP: &str = "done";
const FOCUSED_TARGET: &str = "the focused field";
const SCREEN_TARGET: &str = "the screen";
const WAITED: &str = "waited for the screen";
const CHANGED: &str = "changed";
const UNCHANGED: &str = "unchanged";
pub(super) const EFFECT_UNKNOWN: &str = "sent, its effect unknown";
pub(super) const STEP_LIMIT: &str = "the run took its most steps; resume it to go on";
pub(super) const DECISION_LIMIT: &str = "the run made its most decisions; resume it to go on";
pub(super) const UNCHANGED_LIMIT: &str =
    "the screen stayed the same for the most observations in a row; resume with `guidance`";
pub(super) const TIME_LIMIT: &str = "the run used its time for this call; resume it to go on";
pub(super) const SPEND_LIMIT: &str =
    "the run spent its most on text; resume it with a higher `max_usd`";
pub(super) const ENGINE_BLOCKED: &str =
    "the decision engine judged the goal out of reach from this screen";
pub(super) const PAUSED: &str =
    "the user paused the run; resume it once they let it go on, or ask them to";
pub(super) const TAKEN_OVER: &str =
    "the user took the desktop over; resume the run once they hand it back";
const STALE_TOO_OFTEN: &str = "the window kept changing under each action";
const FAILED_TOO_OFTEN: &str = "the desktop refused the run's actions too often";
const ENGINE_OFF: &str = "the decision engine's `computer` feature is off";
pub(super) const NO_TEXT: &str =
    "no input holds this field's text and the goal does not say it; resume with `text`";
pub(super) const SENSITIVE_FIELD: &str =
    "a password field takes only text the caller passes; resume with `text` or an input";
const UNSURE_INPUT: &str =
    "the engine could not tell which input fills this field; resume with `text`";
pub(super) const SECRET_INPUT: &str =
    "an input typed into a password field goes into no other field; resume with `text`";
pub(super) const NO_FOCUSED_FIELD: &str = "no field that takes text holds the keyboard focus, so nothing was typed; resume with `guidance`";
pub(super) const SCREEN_ONLY: &str = "the window lists no elements and the decision engine does not see the screen; drive it with screenshot and the pointer calls";
pub(super) const NO_EVIDENCE: &str = "the engine judged the goal met, but a fresh look shows neither elements nor an image the engine sees to confirm it; check the desktop yourself";
pub(super) const GRID_UNSURE: &str =
    "the engine could not tell where on the screen to act; resume with `guidance`";
const NO_SCREENSHOT: &str = "the observation came without a screenshot to narrow a point on";
pub(super) const NOT_CONFIRMED: &str = "the screen does not show the goal met yet";
const CONFIRMED: &str = "the screen shows the goal met";
const GRID_NOTE: &str = "Image grid shows part of the screen split into nine numbered boxes. Name the box that holds the center of what the action should land on.";

/// Why a step did not take an action: the run goes on with a fresh observation, or ends.
pub(super) enum Halt {
    Again,
    End(Box<Ending>),
}

impl From<Ending> for Halt {
    fn from(ending: Ending) -> Self {
        Self::End(Box::new(ending))
    }
}

/// What one step did.
#[derive(Debug, PartialEq, Eq)]
enum Took {
    Step,
    /// The desktop refused the input before sending any.
    Stale,
    Failed,
    /// The user's pause held the action back.
    Held,
    /// The run waited for the screen to change before it acts again.
    Settled,
}

/// How an input ended, by what the desktop answered.
enum Effect {
    /// Nothing was sent.
    Stale,
    Known(String),
    Unknown(String),
}

pub(super) struct Drive<'a> {
    driver: &'a Driver,
    decisions: &'a Decisions,
    id: &'a ComputerRunId,
    run: &'a mut Run,
    once: bool,
    /// The desktop's size in its own pixels.
    desktop: (u32, u32),
    /// Steps this call took.
    acted: usize,
    /// Decisions this call asked for.
    made: usize,
    /// What the user steered the run with last, until an action follows it.
    steered: Option<String>,
    /// How long this call waited for the user, out of [`HOLD_WAIT`].
    waited: Duration,
    /// When this call must stop taking steps.
    until: Option<Instant>,
    /// The fingerprint of the newest observation.
    last: Option<u64>,
    /// Observations in a row that looked as the one before.
    unchanged: usize,
    /// The newest input, by its signature, and the observation it went out on.
    sent: Option<(u64, String)>,
    /// The observation an input of unknown effect went out on, which takes no input.
    uncertain: Option<u64>,
    /// How long the next wait for the screen lasts.
    settle: Duration,
    context: DecisionContext,
}

impl<'a> Drive<'a> {
    pub(super) fn new(
        driver: &'a Driver,
        decisions: &'a Decisions,
        id: &'a ComputerRunId,
        run: &'a mut Run,
        once: bool,
        desktop: (u32, u32),
    ) -> Self {
        let own = Instant::now().checked_add(Duration::from_secs(run.max_seconds));
        let until = match (own, driver.deadline) {
            (Some(own), Some(deadline)) => Some(own.min(deadline)),
            (own, deadline) => own.or(deadline),
        };
        Self {
            driver,
            decisions,
            id,
            run,
            once,
            desktop,
            acted: 0,
            made: 0,
            steered: None,
            waited: Duration::ZERO,
            until,
            last: None,
            unchanged: 0,
            sent: None,
            uncertain: None,
            settle: FIRST_SETTLE,
            context: DecisionContext {
                project: Some(driver.directory.to_string_lossy().into_owned()),
                ..DecisionContext::default()
            },
        }
    }

    pub(super) async fn go(mut self) -> Ending {
        let mut stale = 0;
        let mut failed = 0;
        let mut held = 0;
        loop {
            if self.acted >= self.run.max_steps {
                return Ending::limit(STEP_LIMIT);
            }
            if let Some(limit) = self.spent() {
                return Ending::limit(limit);
            }
            match self.step().await {
                Ok(Took::Step) => {
                    stale = 0;
                    failed = 0;
                    held = 0;
                }
                Ok(Took::Settled) => continue,
                Ok(Took::Held) => {
                    held += 1;
                    if held > MAX_HELD_ACTIONS {
                        return Ending::needs(Need::User, PAUSED);
                    }
                    continue;
                }
                Ok(Took::Stale) => {
                    stale += 1;
                    if stale > MAX_STALE_RETRIES {
                        return Ending::blocked(STALE_TOO_OFTEN);
                    }
                    continue;
                }
                Ok(Took::Failed) => {
                    failed += 1;
                    if failed >= MAX_FAILED_ACTIONS {
                        return Ending::blocked(FAILED_TOO_OFTEN);
                    }
                }
                Err(Halt::Again) => continue,
                Err(Halt::End(ending)) => return *ending,
            }
            if self.once {
                return Ending::stepped();
            }
        }
    }

    /// The limit this call reached besides its steps and decisions: its time or its spend.
    fn spent(&self) -> Option<&'static str> {
        if self.until.is_some_and(|until| Instant::now() >= until) {
            return Some(TIME_LIMIT);
        }
        let over = |max: f64| self.run.cost.text_usd.is_some_and(|usd| usd >= max);
        self.run
            .max_usd
            .filter(|max| over(*max))
            .map(|_| SPEND_LIMIT)
    }

    async fn step(&mut self) -> Result<Took, Halt> {
        let screen = self.screen();
        let observation = self.ready(screen).await?;
        let print = fingerprint(&observation, self.last);
        self.notice(print)?;
        if self.uncertain == Some(print) {
            self.wait_for_change().await;
            return Ok(Took::Settled);
        }
        self.uncertain = None;
        let pictured = pictured(&observation, screen);
        if observation.elements.is_empty() && !pictured {
            return Err(Ending::agent(bare(&observation), SCREEN_ONLY).into());
        }
        let (plan, top) = self.plan(&observation, pictured).await?;
        if let Some(status) = shown(&plan) {
            let acting = match &plan {
                Plan::Act(action) => Some(action),
                _ => None,
            };
            self.show(&observation, acting, None, &top, status).await;
        }
        let action = match plan {
            Plan::Act(action) => action,
            Plan::Done(_) => return self.confirm().await,
            Plan::Blocked(_) => return Err(Ending::needs(Need::User, ENGINE_BLOCKED).into()),
            Plan::NeedsText(field) => {
                let ending = match field.as_deref().and_then(|id| find(&observation, id)) {
                    Some(element) => self.needs_text(&observation, element, NO_TEXT),
                    None => Ending::needs(Need::Text, NO_TEXT),
                };
                return Err(ending.into());
            }
            Plan::Guess(p) => return Err(self.lost(guessed(p)).into()),
        };
        if action.op == Op::Wait {
            self.record(Step {
                n: 0,
                op: Op::Wait.name().to_owned(),
                element: None,
                label: None,
                value: None,
                p: Some(action.p),
                outcome: WAITED.to_owned(),
            });
            self.wait_for_change().await;
            return Ok(Took::Step);
        }
        let signature = signature(&observation, &action);
        if self.sent.as_ref() == Some(&(print, signature.clone())) {
            self.wait_for_change().await;
            return Ok(Took::Settled);
        }
        let took = self
            .act(&observation, top, action, (print, signature))
            .await?;
        if took == Took::Step {
            self.steered = None;
        }
        Ok(took)
    }

    /// Counts an observation that looks as the one before, up to the run's most.
    fn notice(&mut self, print: u64) -> Result<(), Halt> {
        let same = self.last == Some(print);
        self.last = Some(print);
        if !same {
            self.unchanged = 0;
            self.settle = FIRST_SETTLE;
            return Ok(());
        }
        self.unchanged += 1;
        match self.unchanged > self.run.max_unchanged {
            true => Err(Ending::limit(UNCHANGED_LIMIT).into()),
            false => Ok(()),
        }
    }

    /// Waits for the screen to change, longer each time it has not.
    async fn wait_for_change(&mut self) {
        self.driver.clock.sleep(self.settle).await;
        self.settle = (self.settle * 2).min(LONGEST_SETTLE);
    }

    /// The desktop once the user lets the run act, out of their pause, waiting for it while the
    /// call's [`HOLD_WAIT`] lasts.
    async fn ready(&mut self, screen: bool) -> Result<ObserveReply, Halt> {
        let mut observation = self.observe(screen).await?;
        let mut held_back = false;
        while paused(&observation) {
            if self.waited >= HOLD_WAIT {
                return Err(Ending::needs(Need::User, PAUSED).into());
            }
            self.driver.clock.sleep(HOLD_POLL).await;
            self.waited += HOLD_POLL;
            held_back = true;
            observation = self.observe(false).await?;
        }
        if screen && held_back {
            observation = self.observe(true).await?;
        }
        Ok(observation)
    }

    /// Tells the desktop's viewers what the run decided: the action it takes, if any, at
    /// `point` of the screenshot when the action has no element, and the likeliest it weighed.
    async fn show(
        &self,
        observation: &ObserveReply,
        action: Option<&Action>,
        point: Option<(u32, u32)>,
        top: &[Action],
        status: StepStatus,
    ) {
        let center = point.or_else(|| {
            let id = action?.target.element()?;
            find(observation, id).map(|element| (element.center[0], element.center[1]))
        });
        let step = RunStep {
            op: action.map(|action| action.op.name().to_owned()),
            target: center.map(|center| self.target_box(observation, center)),
            top: top
                .iter()
                .take(MAX_LIKELY)
                .map(|action| Likely {
                    label: likely_label(observation, action),
                    probability: action.p,
                })
                .collect(),
            status,
        };
        let request = AgentRequest::Drive {
            name: self.driver.name.clone(),
            event: RunEvent::Step {
                run: self.id.to_string(),
                step,
            },
        };
        if let Err(error) = self.driver.ask(request).await {
            tracing::debug!(%error, "a computer run step was not shown");
        }
    }

    /// A box around `center` of the observation's screenshot, in desktop pixels.
    fn target_box(&self, observation: &ObserveReply, (x, y): (u32, u32)) -> [f64; 4] {
        let shot = observation.screenshot.width.max(1);
        let scale = match self.desktop.0 {
            0 => 1.0,
            width => f64::from(width) / f64::from(shot),
        };
        let half = f64::from(TARGET_SIDE) / 2.0;
        let side = f64::from(TARGET_SIDE);
        [
            f64::from(x) * scale - half,
            f64::from(y) * scale - half,
            side,
            side,
        ]
    }

    /// Stops for guidance, quoting what the user steered the run with when the engine could not
    /// act on it.
    fn lost(&self, why: String) -> Ending {
        match &self.steered {
            Some(steer) => Ending::needs(Need::Guidance, unheeded(steer)),
            None => Ending::needs(Need::Guidance, why),
        }
    }

    /// Whether this step's decision sees the screen.
    fn screen(&self) -> bool {
        self.run.images == Images::Auto
            && !self.run.text_only
            && self.decisions.capabilities().images
    }

    /// A fresh look at the desktop, with what the user told the run since the last.
    async fn observe(&mut self, marks: bool) -> Result<ObserveReply, Halt> {
        let request = AgentRequest::Observe {
            name: self.driver.name.clone(),
            max_dimension: None,
            marks,
            run: Some(self.id.to_string()),
        };
        let observed = self.driver.ask(request).await.map_err(Ending::blocked)?;
        let mut observation: ObserveReply =
            serde_json::from_value(observed).map_err(|error| Ending::blocked(error.to_string()))?;
        if let Some(control) = &mut observation.run {
            for steer in control.steer.drain(..) {
                self.run.guidance.push(steer.clone());
                self.steered = Some(steer);
            }
        }
        Ok(observation)
    }

    async fn plan(
        &mut self,
        observation: &ObserveReply,
        pictured: bool,
    ) -> Result<(Plan, Vec<Action>), Halt> {
        let keys: Vec<String> = self.run.inputs.keys().cloned().collect();
        let keys: Vec<&String> = keys.iter().collect();
        let table = table::render(self.run, observation, pictured, Asking::Step);
        let asked = ask::step(&table.shown, &keys, pictured)
            .map_err(|error| Ending::blocked(error.to_string()))?;
        let images = screen_image(observation, pictured);
        let response = self
            .decide(table.text, images, &asked.questions, observation)
            .await?;
        let plan = asked
            .plan(&response)
            .map_err(|why| Ending::needs(Need::Guidance, why))?;
        Ok((plan, asked.ranked(&response)))
    }

    /// Asks the engine, counting the decision. An endpoint that refuses the images gets text
    /// only from then on, and the step starts over.
    async fn decide(
        &mut self,
        text: String,
        images: Vec<DecisionImage>,
        questions: &QuestionSet,
        observation: &ObserveReply,
    ) -> Result<DecisionResponse, Halt> {
        if self.made >= self.run.max_decisions {
            return Err(Ending::limit(DECISION_LIMIT).into());
        }
        self.made += 1;
        self.run.cost.decisions += 1;
        let pictured = !images.is_empty();
        let state = json!({ STATE_FIELD: text });
        let Some(outcome) = self
            .decisions
            .evaluate_with_images(
                DecisionFeature::Computer,
                &state,
                images,
                questions,
                &self.context,
            )
            .await
        else {
            return Err(Ending::agent(bare(observation), ENGINE_OFF).into());
        };
        match outcome.result {
            Ok(response) => {
                self.run.cost.decision_input_tokens += response.usage.input_tokens;
                self.run.cost.decision_output_tokens += response.usage.output_tokens;
                Ok(response)
            }
            Err(DecisionError::Http {
                status: BAD_REQUEST,
                ..
            }) if pictured => {
                self.run.text_only = true;
                Err(Halt::Again)
            }
            Err(error) => Err(Ending::agent(
                bare(observation),
                format!("the decision engine failed: {error}"),
            )
            .into()),
        }
    }

    /// Ends the run once a fresh look at the desktop shows the goal met, and refuses to end it
    /// on a look that gives the engine nothing to judge.
    async fn confirm(&mut self) -> Result<Took, Halt> {
        let screen = self.screen();
        let observation = self.observe(screen).await?;
        let pictured = pictured(&observation, screen);
        if observation.elements.is_empty() && !pictured {
            return Err(Ending::agent(bare(&observation), NO_EVIDENCE).into());
        }
        let questions = ask::goal_met().map_err(|error| Ending::blocked(error.to_string()))?;
        let table = table::render(self.run, &observation, pictured, Asking::Goal);
        let images = screen_image(&observation, pictured);
        let response = self
            .decide(table.text, images, &questions, &observation)
            .await?;
        let met = ask::met(&response).map_err(|why| Ending::needs(Need::Guidance, why))?;
        let confirmed = met >= ACT_CONFIDENCE;
        self.record(Step {
            n: 0,
            op: DONE_OP.to_owned(),
            element: None,
            label: None,
            value: None,
            p: Some(met),
            outcome: if confirmed { CONFIRMED } else { NOT_CONFIRMED }.to_owned(),
        });
        if confirmed {
            self.show(&observation, None, None, &[], StepStatus::Done)
                .await;
            return Err(Ending::done().into());
        }
        Ok(Took::Step)
    }

    /// Sends `action`'s one input. `sent` is the observation's fingerprint and the action's
    /// signature, which the next step does not send again while the screen looks the same.
    async fn act(
        &mut self,
        observation: &ObserveReply,
        top: Vec<Action>,
        action: Action,
        sent: (u64, String),
    ) -> Result<Took, Halt> {
        let name = self.driver.name.clone();
        let mut source = None;
        let mut element = None;
        let request = match (action.op, &action.target) {
            (Op::Type, Target::Element(_) | Target::Focused) => {
                let (found, op) = match &action.target {
                    Target::Focused => (
                        focused(observation)
                            .ok_or(Ending::needs(Need::Guidance, NO_FOCUSED_FIELD))?,
                        ElementOp::TypeFocused,
                    ),
                    _ => (self.element(observation, &action)?, ElementOp::Type),
                };
                let (text, from) = self
                    .text_for(observation, found, action.value.clone())
                    .await?;
                source = Some(from);
                element = Some(found);
                act_request(name, observation, found, op, Some(text))
            }
            (op, Target::Element(_)) if op.points() => {
                let found = self.element(observation, &action)?;
                element = Some(found);
                act_request(name, observation, found, element_op(op), None)
            }
            (op, Target::Screen) if op.points() => {
                let point = self.locate(observation, op).await?;
                self.show(
                    observation,
                    Some(&action),
                    Some(point),
                    &top,
                    StepStatus::Acting,
                )
                .await;
                pointer(name, op, point, &observation.screenshot.screenshot_id)
            }
            (Op::Key, Target::Key(combo)) => AgentRequest::Key {
                name,
                keys: (*combo).to_owned(),
                screenshot: false,
            },
            _ => return Err(Ending::needs(Need::Guidance, choice::MALFORMED).into()),
        };
        let n = self.run.steps.len() + 1;
        (self.driver.progress)(progress_line(n, &action));
        let pre_input = matches!(request, AgentRequest::Act { .. });
        let (outcome, took) = match self.driver.ask(request).await {
            Ok(reply) => match effect(reply) {
                Effect::Stale => return Ok(Took::Stale),
                Effect::Known(outcome) => (outcome, Took::Step),
                Effect::Unknown(reason) => {
                    self.uncertain = Some(sent.0);
                    if self.taken().await {
                        return Err(Ending::needs(Need::User, TAKEN_OVER).into());
                    }
                    (format!("{EFFECT_UNKNOWN}: {reason}"), Took::Step)
                }
            },
            Err(message) if message.contains(RUN_PAUSED) => return Ok(Took::Held),
            Err(message) => {
                if self.taken().await {
                    return Err(Ending::needs(Need::User, TAKEN_OVER).into());
                }
                if !pre_input {
                    self.uncertain = Some(sent.0);
                }
                (
                    format!("failed: {}", clip(&message, ERROR_CHARS)),
                    Took::Failed,
                )
            }
        };
        if source.as_deref() == Some(GIVEN) {
            self.run.supplied = None;
        }
        self.sent = Some(sent);
        self.record(Step {
            n,
            op: action.op.name().to_owned(),
            element: element.map(|element| element.id.clone()),
            label: element.map(|element| clip(&element.label, STEP_LABEL_CHARS)),
            value: source,
            p: Some(action.p),
            outcome,
        });
        Ok(took)
    }

    fn element<'o>(
        &self,
        observation: &'o ObserveReply,
        action: &Action,
    ) -> Result<&'o ElementReply, Halt> {
        action
            .target
            .element()
            .and_then(|id| find(observation, id))
            .ok_or_else(|| Ending::needs(Need::Guidance, choice::MALFORMED).into())
    }

    /// Whether the user took the desktop since the run was approved.
    async fn taken(&self) -> bool {
        let Some(control) = self.driver.control else {
            return false;
        };
        let request = AgentRequest::Get {
            name: self.driver.name.clone(),
        };
        match self.driver.ask(request).await {
            Ok(computer) => computer[CONTROL_FIELD]
                .as_u64()
                .is_some_and(|now| now != control),
            Err(_) => false,
        }
    }

    /// The point of the screenshot that `op` lands on, narrowed through [`LEVELS`] grid levels.
    async fn locate(&mut self, observation: &ObserveReply, op: Op) -> Result<(u32, u32), Halt> {
        let png = observation
            .screenshot
            .png
            .as_deref()
            .and_then(|png| STANDARD.decode(png).ok())
            .ok_or_else(|| Ending::agent(bare(observation), NO_SCREENSHOT))?;
        let questions = ask::cell(op).map_err(|error| Ending::blocked(error.to_string()))?;
        let mut region = Region::SCREEN;
        for level in 1..=LEVELS {
            let picture = grid::picture(&png, region).map_err(Ending::blocked)?;
            let note = format!("{GRID_NOTE} Level {level} of {LEVELS}.");
            let table = table::render(self.run, observation, false, Asking::Grid(&note));
            let response = self
                .decide(table.text, vec![picture], &questions, observation)
                .await?;
            match ask::chosen_cell(&response, &questions) {
                Ok(Some(index)) => region = region.cell(index),
                Ok(None) => return Err(self.lost(GRID_UNSURE.to_owned()).into()),
                Err(why) => return Err(Ending::needs(Need::Guidance, why).into()),
            }
        }
        let screenshot = &observation.screenshot;
        Ok(region.center(screenshot.width, screenshot.height))
    }

    fn record(&mut self, mut step: Step) {
        step.n = self.run.steps.len() + 1;
        self.run.steps.push(step);
        self.acted += 1;
    }

    /// The text `element` takes and where it came from: what the caller resumed with for this
    /// very field, the input the engine picked, or what the side model writes.
    async fn text_for(
        &mut self,
        observation: &ObserveReply,
        element: &ElementReply,
        from: Option<ValueFrom>,
    ) -> Result<(String, String), Halt> {
        let key = field_key(observation, element);
        if let Some((bound, text)) = &self.run.supplied
            && *bound == key
        {
            return Ok((text.clone(), GIVEN.to_owned()));
        }
        let sensitive = sensitive(element);
        if let Some(text) = self.run.composed.get(&key).filter(|_| !sensitive) {
            return Ok((text.clone(), COMPOSED.to_owned()));
        }
        match from {
            Some(ValueFrom::Input(name)) => {
                let Some((index, text)) = self
                    .run
                    .inputs
                    .iter()
                    .enumerate()
                    .find(|(_, (input, _))| **input == name)
                    .map(|(index, (_, text))| (index, text.clone()))
                else {
                    return Err(Ending::needs(Need::Guidance, choice::MALFORMED).into());
                };
                if sensitive {
                    self.run.secret_inputs.insert(name);
                } else if self.run.secret_inputs.contains(&name) {
                    return Err(self.needs_text(observation, element, SECRET_INPUT).into());
                }
                Ok((text, input_id(index)))
            }
            Some(ValueFrom::Unsure(_)) => {
                Err(self.needs_text(observation, element, UNSURE_INPUT).into())
            }
            Some(ValueFrom::Compose) | None => self.compose(observation, element, key).await,
        }
    }

    async fn compose(
        &mut self,
        observation: &ObserveReply,
        element: &ElementReply,
        key: String,
    ) -> Result<(String, String), Halt> {
        if sensitive(element) {
            return Err(self
                .needs_text(observation, element, SENSITIVE_FIELD)
                .into());
        }
        self.run.cost.text_calls += 1;
        let composed = self
            .driver
            .composer
            .compose(&field_prompt(self.run, observation, element))
            .await;
        match composed {
            Ok(Composed { text, usd }) => {
                if let Some(usd) = usd {
                    *self.run.cost.text_usd.get_or_insert(0.0) += usd;
                }
                match text {
                    Some(text) => {
                        self.run.composed.insert(key, text.clone());
                        Ok((text, COMPOSED.to_owned()))
                    }
                    None => Err(self.needs_text(observation, element, NO_TEXT).into()),
                }
            }
            Err(error) => Err(self
                .needs_text(
                    observation,
                    element,
                    format!("the text model failed: {error}; resume with `text`"),
                )
                .into()),
        }
    }

    /// Stops for text for `element`, which a resume with `text` fills there only.
    fn needs_text(
        &mut self,
        observation: &ObserveReply,
        element: &ElementReply,
        reason: impl Into<String>,
    ) -> Ending {
        self.run.pending = Some(field_key(observation, element));
        Ending {
            field: Some(json!({
                "element": element.id,
                "role": element.role,
                "label": clip(&element.label, FIELD_CHARS),
                "window": observation.window.as_deref().map(|window| clip(window, FIELD_CHARS)),
                "sensitive": sensitive(element),
            })),
            ..Ending::needs(Need::Text, reason)
        }
    }
}

fn find<'a>(observation: &'a ObserveReply, id: &str) -> Option<&'a ElementReply> {
    observation.elements.iter().find(|element| element.id == id)
}

/// The listed element that holds the keyboard focus and takes text, which only a focused
/// `type` types into.
fn focused(observation: &ObserveReply) -> Option<&ElementReply> {
    observation.elements.iter().find(|element| {
        element.states.iter().any(|state| state == FOCUSED_STATE) && ask::takes_text(element)
    })
}

fn sensitive(element: &ElementReply) -> bool {
    element.role == PASSWORD_ROLE
}

/// Whether the engine sees this observation's screen.
fn pictured(observation: &ObserveReply, screen: bool) -> bool {
    screen && !screen_image(observation, true).is_empty()
}

/// The observation handed to the calling agent without its images.
fn bare(observation: &ObserveReply) -> Value {
    let mut bare = observation.clone();
    bare.marks = None;
    bare.screenshot.png = None;
    json!(bare)
}

fn screen_image(observation: &ObserveReply, screen: bool) -> Vec<DecisionImage> {
    observation
        .marks
        .as_ref()
        .filter(|_| screen)
        .and_then(|marks| engine_run::decision_image(SCREEN_IMAGE, marks.mime == JPEG, &marks.data))
        .into_iter()
        .collect()
}

/// What tells one look at the desktop from another: the window and its elements when it lists
/// any, else the screenshot. A screenshot the server left out as unchanged looks as `last` did.
fn fingerprint(observation: &ObserveReply, last: Option<u64>) -> u64 {
    let mut hasher = DefaultHasher::new();
    if observation.elements.is_empty() {
        match (&observation.screenshot.png, last) {
            (Some(png), _) => png.hash(&mut hasher),
            (None, Some(last)) => return last,
            (None, None) => observation.screenshot.unchanged_since.hash(&mut hasher),
        }
        return hasher.finish();
    }
    observation.window.hash(&mut hasher);
    for element in &observation.elements {
        element.role.hash(&mut hasher);
        element.label.hash(&mut hasher);
        element.center.hash(&mut hasher);
        element.states.hash(&mut hasher);
        element.text.hash(&mut hasher);
    }
    hasher.finish()
}

/// What tells one action from another across observations, which number their elements anew.
fn signature(observation: &ObserveReply, action: &Action) -> String {
    let target = match &action.target {
        Target::Element(id) => find(observation, id).map_or_else(String::new, |element| {
            format!(
                "{}\u{1f}{}\u{1f}{:?}",
                element.role, element.label, element.center
            )
        }),
        Target::Screen => SCREEN_TARGET.to_owned(),
        Target::Focused => FOCUSED_TARGET.to_owned(),
        Target::Key(combo) => (*combo).to_owned(),
        Target::Nothing => String::new(),
    };
    format!("{}\u{1f}{target}", action.op.name())
}

/// A field by what tells it apart on the desktop, so text written for it fits it again later.
fn field_key(observation: &ObserveReply, element: &ElementReply) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}",
        observation.window.as_deref().unwrap_or_default(),
        element.role,
        element.label
    )
}

fn field_prompt(run: &Run, observation: &ObserveReply, element: &ElementReply) -> String {
    let mut prompt = format!("Goal: {}\n", run.goal);
    for guidance in &run.guidance {
        prompt.push_str(&format!("Guidance: {guidance}\n"));
    }
    prompt.push_str(&format!(
        "Field, from the desktop: {} \"{}\" in window \"{}\"\n",
        element.role,
        clip(&element.label, FIELD_CHARS),
        clip(
            observation.window.as_deref().unwrap_or_default(),
            FIELD_CHARS
        )
    ));
    prompt
}

fn act_request(
    name: String,
    observation: &ObserveReply,
    element: &ElementReply,
    op: ElementOp,
    text: Option<String>,
) -> AgentRequest {
    AgentRequest::Act {
        name,
        observation: observation.observation.clone(),
        element: element.id.clone(),
        op,
        text,
        screenshot: false,
    }
}

fn element_op(op: Op) -> ElementOp {
    match op {
        Op::DoubleClick => ElementOp::DoubleClick,
        Op::RightClick => ElementOp::RightClick,
        _ => ElementOp::Click,
    }
}

/// The pointer call `op` makes at `(x, y)` of screenshot `screenshot_id`.
fn pointer(name: String, op: Op, (x, y): (u32, u32), screenshot_id: &str) -> AgentRequest {
    let screenshot_id = screenshot_id.to_owned();
    match op {
        Op::DoubleClick => AgentRequest::DoubleClick {
            name,
            x,
            y,
            screenshot_id,
            button: PointerButton::Left,
            screenshot: false,
        },
        Op::RightClick => AgentRequest::Click {
            name,
            x,
            y,
            screenshot_id,
            button: PointerButton::Right,
            screenshot: false,
        },
        _ => AgentRequest::Click {
            name,
            x,
            y,
            screenshot_id,
            button: PointerButton::Left,
            screenshot: false,
        },
    }
}

/// How an input ended, from an `act` reply or a pointer or key call's.
fn effect(reply: Value) -> Effect {
    if let Ok(acted) = serde_json::from_value::<ActReply>(reply.clone()) {
        let reason = acted.reason.unwrap_or_default();
        return match acted.result {
            ActResult::StaleBeforeInput => Effect::Stale,
            ActResult::SentEffectUnknown => Effect::Unknown(reason),
            ActResult::Changed => Effect::Known(CHANGED.to_owned()),
            ActResult::Unchanged if reason.is_empty() => Effect::Known(UNCHANGED.to_owned()),
            ActResult::Unchanged => Effect::Known(format!("{UNCHANGED}: {reason}")),
        };
    }
    match serde_json::from_value::<InputReply>(reply) {
        Ok(InputReply {
            settled: true,
            changed: Some(changed),
            ..
        }) => Effect::Known(if changed { CHANGED } else { UNCHANGED }.to_owned()),
        Ok(InputReply {
            settled: true,
            changed: None,
            note: Some(note),
            ..
        }) => Effect::Known(format!("{UNCHANGED}: {note}")),
        Ok(InputReply { note, .. }) => Effect::Unknown(note.unwrap_or_default()),
        Err(error) => Effect::Unknown(error.to_string()),
    }
}

fn progress_line(n: usize, action: &Action) -> String {
    format!(
        "step {n}: {} {} ({:.2})",
        action.op.name(),
        target_name(&action.target),
        action.p
    )
}

fn target_name(target: &Target) -> &str {
    match target {
        Target::Element(id) => id,
        Target::Screen => SCREEN_TARGET,
        Target::Focused => FOCUSED_TARGET,
        Target::Key(combo) => combo,
        Target::Nothing => "",
    }
}

/// Whether the user's pause holds the run back.
fn paused(observation: &ObserveReply) -> bool {
    observation
        .run
        .as_ref()
        .is_some_and(|control| control.paused && !control.step)
}

/// The step status viewers see for `plan`, `None` while it is still being decided.
fn shown(plan: &Plan) -> Option<StepStatus> {
    match plan {
        Plan::Act(_) => Some(StepStatus::Acting),
        Plan::Blocked(_) => Some(StepStatus::Waiting),
        Plan::NeedsText(_) | Plan::Guess(_) => Some(StepStatus::Stopped),
        Plan::Done(_) => None,
    }
}

/// An action as the user watching reads it: the op and what it acts on.
fn likely_label(observation: &ObserveReply, action: &Action) -> String {
    let on = match &action.target {
        Target::Element(id) => find(observation, id).map_or_else(
            || id.clone(),
            |element| format!("\"{}\"", clip(&element.label, STEP_LABEL_CHARS)),
        ),
        target => target_name(target).to_owned(),
    };
    format!("{} {on}", action.op.name()).trim_end().to_owned()
}

fn unheeded(steer: &str) -> String {
    format!(
        "the engine could not act on the user's guidance \"{}\"; resume with `guidance`",
        clip(steer, QUOTE_CHARS)
    )
}

fn guessed(p: f64) -> String {
    format!("no action reached {ACT_CONFIDENCE} (the likeliest had {p:.2}); resume with `guidance`")
}
