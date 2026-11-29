//! One call of a run: observe, decide, act, until the goal is met or the run must stop.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::time::Duration;

use caudra_browser::USER_CONTROLS;
use caudra_browser::agent::AgentRequest;
use caudra_browser::codrive::{
    Likely, MAX_LIKELY, RUN_PAUSED, RunEvent, RunStep, StepStatus, USER_ACTIVE,
};
use caudra_browser::marks::{Image, JPEG};
use caudra_browser::observe::{Element, Observation, Op, STALE_ELEMENT};
use caudra_decision::{
    DecisionError, DecisionImage, DecisionResponse, ImageDetail, ImageType, QuestionSet,
};
use caudra_storage::id::BrowserRunId;
use serde_json::{Value, json};
use url::Url;

use super::ask::{self, Action, Plan, ValueFrom};
use super::table::{self, clip, input_id};
use super::{
    ACT_CONFIDENCE, COMPOSED, Composed, DISAMBIGUATE_CONFIDENCE, Driver, Ending, Field, GIVEN,
    Images, Need, Run, Step, op_name,
};
use crate::decisions::{DecisionContext, DecisionFeature, Decisions};

const STATE_FIELD: &str = "browser";
const SCREEN_IMAGE: &str = "screen";
const BAD_REQUEST: u16 = 400;
/// Actions in a row the page may refuse as stale before the run gives up.
const MAX_STALE_RETRIES: usize = 3;
/// Actions in a row the browser may refuse otherwise.
const MAX_FAILED_ACTIONS: usize = 3;
/// Actions in a row the user's input may hold back once the run saw them idle.
const MAX_HELD_ACTIONS: usize = 10;
/// How long one call of a run waits in all for the user to resume it or stop using the tab before
/// it stops for them. It fits well within the `code` call that runs it.
pub(super) const HOLD_WAIT: Duration = Duration::from_secs(30);
/// How often a held run looks again.
pub(super) const HOLD_POLL: Duration = Duration::from_millis(250);
const QUOTE_CHARS: usize = 200;
const STEP_LABEL_CHARS: usize = 60;
const FIELD_CHARS: usize = 200;
const ERROR_CHARS: usize = 200;
const DONE_OP: &str = "done";
const PAGE_TARGET: &str = "page";
pub(super) const STEP_LIMIT: &str = "the run took its most steps; resume it to go on";
pub(super) const DECISION_LIMIT: &str = "the run made its most decisions; resume it to go on";
pub(super) const ENGINE_BLOCKED: &str =
    "the decision engine judged the goal out of reach from this page";
pub(super) const CHALLENGE_HANDOFF: &str =
    "the page shows a human check a person has to solve; resume the run once it is solved";
const CHALLENGE_STOP: &str = "the page shows a human check the engine would not get past";
pub(super) const PAUSED: &str =
    "the user paused the run; resume it once they let it go on, or ask them to";
pub(super) const USER_BUSY: &str =
    "the user kept using the tab; resume the run once they are done";
pub(super) const TAKEN_OVER: &str =
    "the user took the tab over; resume the run once they hand it back";
const DIALOG_OPEN: &str =
    "a JavaScript dialog is open; answer it with `browser.dialog`, then resume the run";
pub(super) const OUTSIDE_ORIGINS: &str = "the page left the run's allowed origins";
pub(super) const STALE_TOO_OFTEN: &str = "the page kept changing under each action";
const FAILED_TOO_OFTEN: &str = "the browser refused the run's actions too often";
const ENGINE_OFF: &str = "the decision engine's `browser` feature is off";
pub(super) const NO_TEXT: &str =
    "no input holds this field's text and the goal does not say it; resume with `text`";
pub(super) const SENSITIVE_FIELD: &str = "a password or one-time code field takes only text the caller passes; resume with `text` or an input";
const UNSURE_INPUT: &str =
    "the engine could not tell which input fills this field; resume with `text`";
pub(super) const SECRET_INPUT: &str = "an input typed into a password or one-time code field goes into no other field; resume with `text`";
pub(super) const FIELD_MOVED: &str =
    "the field the text was for is no longer where it was; resume with `text` again";
const NOT_CONFIRMED: &str = "the page does not show the goal met yet";
const CONFIRMED: &str = "the page shows the goal met";
const CANDIDATES_NOTE: &str =
    "The last decision was unsure between a few actions: pick the one that moves toward the goal.";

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
enum Took {
    Step,
    Stale,
    Failed,
    /// The user's input held the action back.
    Held,
}

pub(super) struct Drive<'a> {
    driver: &'a Driver,
    decisions: &'a Decisions,
    id: BrowserRunId,
    run: &'a mut Run,
    once: bool,
    /// Steps this call took.
    acted: usize,
    /// Decisions this call asked for.
    made: usize,
    /// What the user steered the run with last, until an action follows it.
    steered: Option<String>,
    /// How long this call waited for the user, out of [`HOLD_WAIT`].
    waited: Duration,
    context: DecisionContext,
}

impl<'a> Drive<'a> {
    pub(super) fn new(
        driver: &'a Driver,
        decisions: &'a Decisions,
        id: BrowserRunId,
        run: &'a mut Run,
        once: bool,
    ) -> Self {
        Self {
            driver,
            decisions,
            id,
            run,
            once,
            acted: 0,
            made: 0,
            steered: None,
            waited: Duration::ZERO,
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
            match self.step().await {
                Ok(Took::Step) => {
                    stale = 0;
                    failed = 0;
                    held = 0;
                }
                Ok(Took::Held) => {
                    held += 1;
                    if held > MAX_HELD_ACTIONS {
                        return Ending::needs(Need::User, USER_BUSY);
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

    async fn step(&mut self) -> Result<Took, Halt> {
        let screen = self.screen();
        let observation = self.ready(screen).await?;
        self.check(&observation)?;
        let (plan, top) = self.plan(&observation, screen).await?;
        if let Some(status) = shown(&plan) {
            let acting = match &plan {
                Plan::Act(action) => Some(action),
                _ => None,
            };
            self.show(&observation, acting, &top, status).await;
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
            Plan::Handoff(_) => return Err(Ending::needs(Need::User, CHALLENGE_HANDOFF).into()),
            Plan::Stop(_) => return Err(Ending::blocked(CHALLENGE_STOP).into()),
            Plan::Guess(p) => return Err(self.lost(guessed(p)).into()),
            Plan::Unsure(candidates) => {
                let chosen = self.disambiguate(&observation, candidates).await;
                let status = match chosen {
                    Ok(_) => StepStatus::Acting,
                    Err(_) => StepStatus::Stopped,
                };
                self.show(&observation, chosen.as_ref().ok(), &top, status)
                    .await;
                chosen?
            }
        };
        let took = self.act(&observation, action).await?;
        if let Took::Step = took {
            self.steered = None;
        }
        Ok(took)
    }

    /// The page once the user lets the run act: after their input stops and out of their pause,
    /// waiting for both while the call's [`HOLD_WAIT`] lasts.
    async fn ready(&mut self, screen: bool) -> Result<Observation, Halt> {
        let mut observation = self.observe(screen, Vec::new()).await?;
        let mut held_back = false;
        while let Some(reason) = held(&observation) {
            if self.waited >= HOLD_WAIT {
                return Err(Ending::needs(Need::User, reason).into());
            }
            self.driver.clock.sleep(HOLD_POLL).await;
            self.waited += HOLD_POLL;
            held_back = true;
            observation = self.observe(false, Vec::new()).await?;
        }
        if screen && held_back {
            observation = self.observe(true, Vec::new()).await?;
        }
        Ok(observation)
    }

    /// Tells the tab's viewers what the run decided: the action it takes, if any, and the
    /// likeliest it weighed.
    async fn show(
        &self,
        observation: &Observation,
        action: Option<&Action>,
        top: &[Action],
        status: StepStatus,
    ) {
        let step = RunStep {
            op: action.map(|action| op_name(action.op).to_owned()),
            target: action
                .and_then(|action| action.target.element())
                .and_then(|id| find(observation, id))
                .map(|element| element.bbox.map(|side| side as f64)),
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
            tab: self.run.tab.clone(),
            event: RunEvent::Step {
                run: self.id.to_string(),
                step,
            },
        };
        if let Err(error) = self.driver.ask(request).await {
            tracing::debug!(%error, "a run step was not shown");
        }
    }

    /// Stops for guidance: quoting what the user steered the run with when the engine could not
    /// act on it.
    fn lost(&self, why: String) -> Ending {
        match &self.steered {
            Some(steer) => Ending::needs(Need::Guidance, unheeded(steer)),
            None => Ending::needs(Need::Guidance, why),
        }
    }

    /// Whether this step's decision sees the page.
    fn screen(&self) -> bool {
        self.run.images == Images::Auto
            && !self.run.text_only
            && self.decisions.capabilities().images
    }

    /// A fresh look at the page, refused before any of it goes further when the page left the
    /// run's allowed origins.
    async fn observe(&mut self, marks: bool, crops: Vec<String>) -> Result<Observation, Halt> {
        let request = AgentRequest::Observe {
            tab: self.run.tab.clone(),
            marks,
            crops,
            run: Some(self.id.to_string()),
        };
        let observed = self.driver.ask(request).await.map_err(refusal)?;
        let mut observation: Observation = serde_json::from_value(observed)
            .map_err(|error| Ending::blocked(error.to_string()))?;
        self.run.tab = Some(observation.tab.clone());
        if let Some(allowed) = &self.run.allowed_origins
            && !allowed_origin(&observation.url, allowed)
        {
            return Err(Ending::blocked(OUTSIDE_ORIGINS).into());
        }
        if let Some(control) = &mut observation.run {
            for steer in control.steer.drain(..) {
                self.run.guidance.push(steer.clone());
                self.steered = Some(steer);
            }
        }
        Ok(observation)
    }

    fn check(&self, observation: &Observation) -> Result<(), Halt> {
        match observation.dialog {
            Some(_) => Err(Ending::needs(Need::User, DIALOG_OPEN).into()),
            None => Ok(()),
        }
    }

    async fn plan(
        &mut self,
        observation: &Observation,
        screen: bool,
    ) -> Result<(Plan, Vec<Action>), Halt> {
        let keys: Vec<String> = self.run.inputs.keys().cloned().collect();
        let keys: Vec<&String> = keys.iter().collect();
        let table = table::render(self.run, observation, screen, None);
        let asked = ask::step(&table.shown, &keys, observation.challenge.is_some())
            .map_err(|error| Ending::blocked(error.to_string()))?;
        let images = screen_image(observation, screen);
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
        observation: &Observation,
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
                DecisionFeature::Browser,
                &state,
                images,
                questions,
                &self.context,
            )
            .await
        else {
            return Err(hand_back(observation, ENGINE_OFF.to_owned()));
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
            Err(error) => Err(hand_back(
                observation,
                format!("the decision engine failed: {error}"),
            )),
        }
    }

    /// Ends the run once a fresh look at the page shows the goal met.
    async fn confirm(&mut self) -> Result<Took, Halt> {
        let screen = self.screen();
        let observation = self.observe(screen, Vec::new()).await?;
        let questions = ask::goal_met().map_err(|error| Ending::blocked(error.to_string()))?;
        let table = table::render(self.run, &observation, screen, None);
        let images = screen_image(&observation, screen);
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
            self.show(&observation, None, &[], StepStatus::Done).await;
            return Err(Ending::done().into());
        }
        Ok(Took::Step)
    }

    /// Compares the likeliest actions in one request, each element shown in an image of its own
    /// when the engine takes images.
    async fn disambiguate(
        &mut self,
        observation: &Observation,
        candidates: Vec<Action>,
    ) -> Result<Action, Halt> {
        let mut ids: Vec<String> = Vec::new();
        for id in candidates.iter().filter_map(|action| action.target.element()) {
            if !ids.iter().any(|seen| seen == id) {
                ids.push(id.to_owned());
            }
        }
        let mut images = Vec::new();
        if self.screen() && !ids.is_empty() {
            let cropped = self.observe(false, ids).await?;
            if cropped.page_key != observation.page_key {
                return Err(Halt::Again);
            }
            images = candidates
                .iter()
                .enumerate()
                .filter_map(|(index, action)| {
                    let id = action.target.element()?;
                    let crop = cropped.crops.iter().find(|crop| crop.element == id)?;
                    decision_image(&ask::candidate_key(index), &crop.image)
                })
                .collect();
        }
        let on_elements = candidates
            .iter()
            .filter(|action| action.target.element().is_some())
            .count();
        let pictured = !images.is_empty() && images.len() == on_elements;
        if !pictured {
            images.clear();
        }
        let questions = ask::candidates(&candidates, pictured)
            .map_err(|error| Ending::blocked(error.to_string()))?;
        let table = table::render(self.run, observation, false, Some(CANDIDATES_NOTE));
        let response = self
            .decide(table.text, images, &questions, observation)
            .await?;
        match ask::chosen(&response, &candidates) {
            Ok(Some(action)) => Ok(action),
            Ok(None) => Err(self.lost(unsure(&candidates)).into()),
            Err(why) => Err(Ending::needs(Need::Guidance, why).into()),
        }
    }

    async fn act(&mut self, observation: &Observation, action: Action) -> Result<Took, Halt> {
        let element = match action.target.element() {
            Some(id) => Some(
                find(observation, id).ok_or(Ending::needs(Need::Guidance, ask::MALFORMED))?,
            ),
            None => None,
        };
        let (value, source) = match (action.op, element) {
            (Op::Type | Op::Select, Some(element)) => {
                let (text, source) = self
                    .text_for(observation, element, action.value.clone())
                    .await?;
                (Some(text), Some(source))
            }
            _ => (None, None),
        };
        let n = self.run.steps.len() + 1;
        (self.driver.progress)(progress_line(n, &action));
        let request = AgentRequest::Perform {
            tab: self.run.tab.clone(),
            op: action.op,
            element: element.map(|element| element.id.clone()),
            guard: element.map(|element| element.guard.clone()),
            value,
        };
        let (outcome, took) = match self.driver.ask(request).await {
            Ok(reply) => {
                if source.as_deref() == Some(GIVEN) {
                    self.run.supplied = None;
                }
                (outcome(&reply), Took::Step)
            }
            Err(message) if message.contains(STALE_ELEMENT) => return Ok(Took::Stale),
            Err(message) if message.contains(USER_ACTIVE) || message.contains(RUN_PAUSED) => {
                return Ok(Took::Held);
            }
            Err(message) if message.contains(USER_CONTROLS) => {
                return Err(Ending::needs(Need::User, TAKEN_OVER).into());
            }
            Err(message) => (
                format!("failed: {}", clip(&message, ERROR_CHARS)),
                Took::Failed,
            ),
        };
        self.record(Step {
            n,
            op: op_name(action.op).to_owned(),
            element: element.map(|element| element.id.clone()),
            label: element.map(|element| clip(&element.label, STEP_LABEL_CHARS)),
            value: source,
            p: Some(action.p),
            outcome,
        });
        Ok(took)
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
        observation: &Observation,
        element: &Element,
        from: Option<ValueFrom>,
    ) -> Result<(String, String), Halt> {
        let here = field(observation, element);
        if let Some((bound, text)) = &self.run.supplied
            && *bound == here
        {
            return Ok((text.clone(), GIVEN.to_owned()));
        }
        if self
            .run
            .supplied
            .as_ref()
            .is_some_and(|(bound, _)| bound.key == here.key)
        {
            self.run.supplied = None;
            return Err(self.needs_text(observation, element, FIELD_MOVED).into());
        }
        if let Some(text) = self
            .run
            .composed
            .get(&here.key)
            .filter(|_| !element.sensitive)
        {
            return Ok((text.clone(), COMPOSED.to_owned()));
        }
        match from {
            Some(ValueFrom::Input(name)) => {
                let Some((index, text)) = self
                    .run
                    .inputs
                    .iter()
                    .enumerate()
                    .find(|(_, (key, _))| **key == name)
                    .map(|(index, (_, text))| (index, text.clone()))
                else {
                    return Err(Ending::needs(Need::Guidance, ask::MALFORMED).into());
                };
                if element.sensitive {
                    self.run.secret_inputs.insert(name);
                } else if self.run.secret_inputs.contains(&name) {
                    return Err(self.needs_text(observation, element, SECRET_INPUT).into());
                }
                Ok((text, input_id(index)))
            }
            Some(ValueFrom::Unsure(_)) => {
                Err(self.needs_text(observation, element, UNSURE_INPUT).into())
            }
            Some(ValueFrom::Compose) | None => self.compose(observation, element, here.key).await,
        }
    }

    async fn compose(
        &mut self,
        observation: &Observation,
        element: &Element,
        key: String,
    ) -> Result<(String, String), Halt> {
        if element.sensitive {
            return Err(self
                .needs_text(observation, element, SENSITIVE_FIELD)
                .into());
        }
        self.run.cost.text_calls += 1;
        let composed = self
            .driver
            .composer
            .compose(&field_prompt(self.run, element))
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
        observation: &Observation,
        element: &Element,
        reason: impl Into<String>,
    ) -> Ending {
        self.run.pending = Some(field(observation, element));
        Ending {
            field: Some(json!({
                "element": element.id,
                "role": element.role,
                "label": clip(&element.label, FIELD_CHARS),
                "nearby": clip(&element.nearby, FIELD_CHARS),
                "sensitive": element.sensitive,
            })),
            ..Ending::needs(Need::Text, reason)
        }
    }
}

fn find<'a>(observation: &'a Observation, id: &str) -> Option<&'a Element> {
    observation
        .elements
        .iter()
        .find(|element| element.id == id)
}

/// How a refused observation ends the run: waiting for the user when they took the tab over.
pub(super) fn refusal(message: String) -> Ending {
    match message.contains(USER_CONTROLS) {
        true => Ending::needs(Need::User, TAKEN_OVER),
        false => Ending::blocked(message),
    }
}

/// The page handed to the calling agent without its images.
fn hand_back(observation: &Observation, reason: String) -> Halt {
    let mut bare = observation.clone();
    bare.marks = None;
    bare.crops.clear();
    Ending::agent(json!(bare), Some(reason)).into()
}

fn screen_image(observation: &Observation, screen: bool) -> Vec<DecisionImage> {
    observation
        .marks
        .as_ref()
        .filter(|_| screen)
        .and_then(|marks| decision_image(SCREEN_IMAGE, marks))
        .into_iter()
        .collect()
}

fn decision_image(id: &str, image: &Image) -> Option<DecisionImage> {
    let bytes = STANDARD.decode(&image.data).ok()?;
    Some(DecisionImage {
        id: id.to_owned(),
        media_type: match image.mime == JPEG {
            true => ImageType::Jpeg,
            false => ImageType::Png,
        },
        bytes: bytes.into(),
        detail: ImageDetail::Auto,
    })
}

/// Whether `url` lies on one of `allowed`, each an origin such as `https://example.com`.
fn allowed_origin(url: &str, allowed: &[String]) -> bool {
    let origin = |url: &str| Url::parse(url).ok().map(|url| url.origin());
    let Some(page) = origin(url).filter(|origin| origin.is_tuple()) else {
        return false;
    };
    allowed
        .iter()
        .any(|allowed| origin(allowed).as_ref() == Some(&page))
}

fn field(observation: &Observation, element: &Element) -> Field {
    Field {
        tab: observation.tab.clone(),
        origin: Url::parse(&observation.url)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default(),
        page: observation.page_key.clone(),
        element: element.id.clone(),
        key: field_key(element),
    }
}

/// A field by what tells it apart on the page, so text written for it fits it again later.
fn field_key(element: &Element) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}",
        element.role, element.label, element.nearby
    )
}

fn field_prompt(run: &Run, element: &Element) -> String {
    let mut prompt = format!("Goal: {}\n", run.goal);
    for guidance in &run.guidance {
        prompt.push_str(&format!("Guidance: {guidance}\n"));
    }
    prompt.push_str(&format!(
        "Field, from the page: {} \"{}\" near \"{}\"\n",
        element.role,
        clip(&element.label, FIELD_CHARS),
        clip(&element.nearby, FIELD_CHARS)
    ));
    if !element.options.is_empty() {
        let options: Vec<String> = element
            .options
            .iter()
            .map(|option| format!("\"{}\"", clip(&option.label, FIELD_CHARS)))
            .collect();
        prompt.push_str(&format!("Options: {}\n", options.join(", ")));
    }
    prompt
}

fn progress_line(n: usize, action: &Action) -> String {
    format!(
        "step {n}: {} {} ({:.2})",
        op_name(action.op),
        action.target.element().unwrap_or(PAGE_TARGET),
        action.p
    )
}

/// What a perform did, in a few words.
fn outcome(reply: &Value) -> String {
    let mut said = Vec::new();
    if let Some(url) = reply["navigated"]["url"].as_str() {
        said.push(format!("navigated to {url}"));
    }
    if reply["dialog"].is_object() {
        said.push("opened a dialog".to_owned());
    }
    if reply["new_tabs"].as_array().is_some_and(|tabs| !tabs.is_empty()) {
        said.push("opened a new tab".to_owned());
    }
    if reply["downloads"]
        .as_array()
        .is_some_and(|downloads| !downloads.is_empty())
    {
        said.push("started a download".to_owned());
    }
    if !reply["challenge"].is_null() {
        said.push("the page shows a human check".to_owned());
    }
    match said.is_empty() {
        true => "ok".to_owned(),
        false => said.join(", "),
    }
}

/// Why the user holds the run back, `None` when it may act.
fn held(observation: &Observation) -> Option<&'static str> {
    let control = observation.run.as_ref()?;
    if control.user_active {
        Some(USER_BUSY)
    } else if control.paused && !control.step {
        Some(PAUSED)
    } else {
        None
    }
}

/// The step status viewers see for `plan`, `None` while it is still being decided.
fn shown(plan: &Plan) -> Option<StepStatus> {
    match plan {
        Plan::Act(_) => Some(StepStatus::Acting),
        Plan::Blocked(_) | Plan::Handoff(_) => Some(StepStatus::Waiting),
        Plan::NeedsText(_) | Plan::Stop(_) | Plan::Guess(_) => Some(StepStatus::Stopped),
        Plan::Done(_) | Plan::Unsure(_) => None,
    }
}

/// An action as the user watching reads it: the op and the element's label.
fn likely_label(observation: &Observation, action: &Action) -> String {
    let on = action
        .target
        .element()
        .and_then(|id| find(observation, id))
        .map_or_else(
            || PAGE_TARGET.to_owned(),
            |element| format!("\"{}\"", clip(&element.label, STEP_LABEL_CHARS)),
        );
    format!("{} {on}", op_name(action.op))
}

fn unheeded(steer: &str) -> String {
    format!(
        "the engine could not act on the user's guidance \"{}\"; resume with `guidance`",
        clip(steer, QUOTE_CHARS)
    )
}

fn guessed(p: f64) -> String {
    format!(
        "no action reached {DISAMBIGUATE_CONFIDENCE} (the likeliest had {p:.2}); resume with `guidance`"
    )
}

fn unsure(candidates: &[Action]) -> String {
    let listed: Vec<String> = candidates
        .iter()
        .map(|action| {
            format!(
                "{} {} ({:.2})",
                op_name(action.op),
                action.target.element().unwrap_or(PAGE_TARGET),
                action.p
            )
        })
        .collect();
    format!(
        "the engine was unsure between {}; resume with `guidance`",
        listed.join(", ")
    )
}

#[cfg(test)]
mod tests;
