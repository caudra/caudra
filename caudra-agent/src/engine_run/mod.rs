//! What the decision engine's runs share. `browser.run` drives a tab and `computer.run` a
//! computer's desktop toward a goal, one observed step at a time: each step asks one decision
//! request for the next action, a side model writes the text a field needs when the caller gave
//! none, and a run that cannot go on is held, so the caller can resume it with the text or
//! guidance it lacked.

pub(crate) mod choice;
mod compose;

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_decision::{DecisionImage, ImageDetail, ImageType};
use caudra_storage::DescriptiveIdCandidates;
use caudra_storage::id::{SlugId, SlugKind};
use serde::{Deserialize, Serialize};

use crate::decisions::{DecisionFeature, Decisions};

pub(crate) use compose::{Compose, Composed, SideComposer};

/// The least probability an action needs before a driver takes it. Calibrated on a form against
/// an OpenAI-protocol decision model: right actions scored 0.73 to 0.88 jointly over operation and
/// target, wrong ones 0.15 at most.
pub(crate) const ACT_CONFIDENCE: f64 = 0.7;
/// Runs one process keeps for resuming, the one used longest ago dropped first.
const MAX_HELD_RUNS: usize = 32;
/// Runs one session keeps for resuming, within [`MAX_HELD_RUNS`].
pub(crate) const MAX_SESSION_HELD_RUNS: usize = 8;
pub(crate) const MAX_INPUTS: usize = 32;
const MAX_INPUT_NAME_CHARS: usize = 64;
const GOAL_CHARS: usize = 2_000;
const GUIDANCE_CHARS: usize = 500;
const SHOWN_STEPS: usize = 10;
/// The guidance texts a run keeps and a decision reads, the newest.
const MAX_GUIDANCE: usize = 8;
const ELLIPSIS: char = '…';
pub(crate) const GOAL_REQUIRED: &str = "a run needs a `goal`, or `resume` with a run id";
pub(crate) const UNKNOWN_RUN: &str =
    "no run with that id is waiting in this session; it finished, is running, or was dropped";
const RUNS_EXHAUSTED: &str = "this process started too many runs toward that goal; reword it";
/// What a run is called when its goal spells no id.
const RUN_LABEL: &str = "run";
pub(crate) const NOT_WAITING_FOR_TEXT: &str =
    "the run is not waiting for text; pass `inputs` or `guidance` instead";
/// Where typed text came from when no input held it.
pub(crate) const COMPOSED: &str = "composed";
pub(crate) const GIVEN: &str = "given";

/// Whether the decision engine also sees the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Images {
    /// When the endpoint takes images.
    #[default]
    Auto,
    Off,
}

/// One action a driver took, as the result and the next decision read it.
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
    /// What priced decisions cost, `None` when none was priced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_usd: Option<f64>,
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
    /// A `step` call took its one action.
    Stepped,
    /// The user holds what the run drives, and the session waits for them to hand it back.
    Waiting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Need {
    Text,
    Guidance,
    User,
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

/// The engine when it is active for `feature`.
pub(crate) fn engine(
    decisions: Option<&Decisions>,
    feature: &DecisionFeature,
) -> Option<Decisions> {
    decisions
        .filter(|decisions| decisions.endpoint().is_some() && decisions.enabled(feature))
        .cloned()
}

/// Refuses `inputs` that would make a run hold more than `total` inputs or a name too long to list.
pub(crate) fn bounded(inputs: &BTreeMap<String, String>, total: usize) -> Result<(), String> {
    let long = |name: &String| name.chars().count() > MAX_INPUT_NAME_CHARS;
    match total > MAX_INPUTS || inputs.keys().any(long) {
        true => Err(too_many_inputs()),
        false => Ok(()),
    }
}

pub(crate) fn too_many_inputs() -> String {
    format!(
        "a run takes at most {MAX_INPUTS} inputs, each named in at most {MAX_INPUT_NAME_CHARS} characters"
    )
}

struct HeldRun<R> {
    session: String,
    run: R,
    /// When the run was last held, in holds of this process.
    used: u64,
}

/// The runs a process keeps for resuming, by session, and every id its runs went by.
pub(crate) struct HeldRuns<K: SlugKind, R> {
    runs: BTreeMap<SlugId<K>, HeldRun<R>>,
    holds: u64,
    /// Every id a run of this process went by, so none goes to another run while it runs.
    minted: HashSet<SlugId<K>>,
}

impl<K: SlugKind, R> Default for HeldRuns<K, R> {
    fn default() -> Self {
        Self {
            runs: BTreeMap::new(),
            holds: 0,
            minted: HashSet::new(),
        }
    }
}

impl<K: SlugKind, R> HeldRuns<K, R> {
    /// Keeps run `id` for `session` to resume. A run of no session is never kept, since no call
    /// could prove it may resume it.
    pub(crate) fn hold(&mut self, id: SlugId<K>, session: Option<String>, run: R) {
        let Some(session) = session else {
            return;
        };
        self.holds += 1;
        let used = self.holds;
        self.runs.insert(
            id,
            HeldRun {
                session: session.clone(),
                run,
                used,
            },
        );
        while self
            .runs
            .values()
            .filter(|held| held.session == session)
            .count()
            > MAX_SESSION_HELD_RUNS
        {
            self.evict(|held| held.session == session);
        }
        while self.runs.len() > MAX_HELD_RUNS {
            self.evict(|_| true);
        }
    }

    /// An id no run of this process went by, spelled after `goal` the way tab names are, such as
    /// `brn_sign-in-staging`.
    pub(crate) fn mint(&mut self, goal: &str, longest: usize) -> Result<SlugId<K>, &'static str> {
        let id = DescriptiveIdCandidates::short(goal, longest)
            .unwrap_or_else(|| DescriptiveIdCandidates::new(RUN_LABEL, RUN_LABEL))
            .filter_map(|body| SlugId::<K>::from_body(&body).ok())
            .find(|id| !self.minted.contains(id))
            .ok_or(RUNS_EXHAUSTED)?;
        self.minted.insert(id.clone());
        Ok(id)
    }

    /// The held run `id` of `session`, which no other call may resume until it is held again.
    /// `shape` tells a caller what an id looks like when `id` is none.
    pub(crate) fn take(
        &mut self,
        id: &str,
        session: Option<&str>,
        shape: &str,
    ) -> Result<(SlugId<K>, R), String> {
        let id: SlugId<K> = id.parse().map_err(|error| format!("{error}; {shape}"))?;
        match self.runs.get(&id) {
            Some(held) if Some(held.session.as_str()) == session => self
                .runs
                .remove(&id)
                .map(|held| (id, held.run))
                .ok_or_else(|| UNKNOWN_RUN.to_owned()),
            _ => Err(UNKNOWN_RUN.to_owned()),
        }
    }

    /// Drops the run used longest ago of those `of` picks.
    fn evict(&mut self, of: impl Fn(&HeldRun<R>) -> bool) {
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

/// What every decision of a run reads first: the goal, the guidance, the inputs by id, and the
/// newest steps. `extra` follows the steps.
pub(crate) fn brief(
    goal: &str,
    guidance: &[String],
    inputs: &BTreeMap<String, String>,
    steps: &[Step],
    extra: Option<&str>,
) -> String {
    let mut head = intro(goal, guidance, inputs);
    head.push_str(&history(steps));
    if let Some(extra) = extra {
        head.push_str(extra);
        head.push('\n');
    }
    head
}

/// The goal, the newest [`MAX_GUIDANCE`] guidance texts, and the inputs by id: what the agent
/// and the user told a run, each cut to its bound.
pub(crate) fn intro(goal: &str, guidance: &[String], inputs: &BTreeMap<String, String>) -> String {
    let mut head = String::new();
    let _ = writeln!(head, "Goal: {}", clip(goal, GOAL_CHARS));
    for guidance in &guidance[guidance.len().saturating_sub(MAX_GUIDANCE)..] {
        let _ = writeln!(head, "Guidance: {}", clip(guidance, GUIDANCE_CHARS));
    }
    if !inputs.is_empty() {
        let named: Vec<String> = inputs
            .keys()
            .enumerate()
            .map(|(index, key)| format!("{} = {key}", input_id(index)))
            .collect();
        let _ = writeln!(head, "Inputs the agent gave, by id: {}", named.join(", "));
    }
    head
}

/// The newest [`SHOWN_STEPS`] steps, empty when there are none.
pub(crate) fn history(steps: &[Step]) -> String {
    let mut shown = String::new();
    if !steps.is_empty() {
        shown.push_str("Steps so far, newest last:\n");
        for step in &steps[steps.len().saturating_sub(SHOWN_STEPS)..] {
            let _ = writeln!(shown, "{}", history_line(step));
        }
    }
    shown
}

/// Adds `text` to a run's guidance, dropping the oldest past [`MAX_GUIDANCE`].
pub(crate) fn guide(guidance: &mut Vec<String>, text: String) {
    guidance.push(text);
    let over = guidance.len().saturating_sub(MAX_GUIDANCE);
    guidance.drain(..over);
}

/// The id an input goes by in a decision: its keys are the caller's, never sent as choices.
pub(crate) fn input_id(index: usize) -> String {
    format!("i{}", index + 1)
}

/// One step as the next decision reads it.
pub(crate) fn history_line(step: &Step) -> String {
    let mut line = format!("{}. {}", step.n, step.op);
    if let Some(element) = &step.element {
        let _ = write!(line, " {element}");
    }
    if let Some(label) = &step.label {
        let _ = write!(line, " \"{label}\"");
    }
    if let Some(value) = &step.value {
        let _ = write!(line, " with {value}");
    }
    let _ = write!(line, ": {}", step.outcome);
    line
}

/// `text` with at most `limit` characters, the cut marked.
pub(crate) fn clip(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}{ELLIPSIS}", &flat[..cut]),
        None => flat,
    }
}

/// An image in base64 as a decision request carries it, `None` when it does not decode.
pub(crate) fn decision_image(id: &str, jpeg: bool, data: &str) -> Option<DecisionImage> {
    let bytes = STANDARD.decode(data).ok()?;
    Some(DecisionImage {
        id: id.to_owned(),
        media_type: match jpeg {
            true => ImageType::Jpeg,
            false => ImageType::Png,
        },
        bytes: bytes.into(),
        detail: ImageDetail::Auto,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use caudra_storage::id::{BrowserRun, BrowserRunId};
    use test_case::test_case;

    use super::{HeldRuns, MAX_GUIDANCE, MAX_SESSION_HELD_RUNS, UNKNOWN_RUN, brief, guide, intro};

    const QUOTA_GOAL: &str = "Fill the quota form";
    const GOAL: &str = "Sign up for the newsletter";
    const STAGING_GOAL: &str = "Sign in to staging, then open the dashboard";
    const STAGING_BODY: &str = "sign-in-staging-open";
    const STAGING_RUN: &str = "brn_sign-in-staging-open";
    const UNSPELLABLE_GOAL: &str = "東京";
    const UNSPELLED_RUN: &str = "brn_run";
    const SESSION: &str = "shapes";
    const SHAPE: &str = "run ids look like brn_sign-in-staging";
    const LONGEST: usize = 24;
    const STEERED: &str = "use the work address";
    const OLDEST_STEER: &str = "try the other form";

    type Runs = HeldRuns<BrowserRun, usize>;

    #[test]
    fn a_session_keeps_the_runs_it_used_last() {
        let mut runs = Runs::default();
        let session = Some("quota".to_owned());
        let ids: Vec<BrowserRunId> = (0..=MAX_SESSION_HELD_RUNS)
            .map(|_| runs.mint(QUOTA_GOAL, LONGEST).unwrap())
            .collect();
        for id in &ids[..MAX_SESSION_HELD_RUNS] {
            runs.hold(id.clone(), session.clone(), 0);
        }
        let (first, taken) = runs
            .take(ids[0].as_str(), session.as_deref(), SHAPE)
            .unwrap();
        runs.hold(first, session.clone(), taken);

        runs.hold(ids[MAX_SESSION_HELD_RUNS].clone(), session.clone(), 0);

        let mut kept = |id: &BrowserRunId| runs.take(id.as_str(), session.as_deref(), SHAPE).err();
        assert_eq!(kept(&ids[0]), None);
        assert_eq!(kept(&ids[1]).as_deref(), Some(UNKNOWN_RUN));
        assert_eq!(kept(&ids[MAX_SESSION_HELD_RUNS]), None);
    }

    #[test]
    fn a_run_of_no_session_is_never_kept() {
        let mut runs = Runs::default();
        let id = runs.mint(GOAL, LONGEST).unwrap();

        runs.hold(id.clone(), None, 0);

        assert_eq!(
            runs.take(id.as_str(), None, SHAPE).err().as_deref(),
            Some(UNKNOWN_RUN)
        );
    }

    #[test]
    fn a_run_is_named_after_its_goal_and_never_shares_an_id() {
        let mut runs = Runs::default();
        let names: Vec<String> = [STAGING_GOAL, STAGING_GOAL, UNSPELLABLE_GOAL]
            .into_iter()
            .map(|goal| runs.mint(goal, LONGEST).unwrap().into_string())
            .collect();

        assert_eq!(names[0], STAGING_RUN);
        assert_eq!(names[1], format!("{STAGING_RUN}-2"));
        assert!(names[2].starts_with(UNSPELLED_RUN), "{}", names[2]);
    }

    #[test_case(STAGING_BODY ; "bare")]
    #[test_case("tab_sign-in-staging" ; "foreign_prefix")]
    fn a_run_id_of_another_shape_is_refused_with_the_shape_it_takes(id: &str) {
        let refusal = Runs::default()
            .take(id, Some(SESSION), SHAPE)
            .err()
            .unwrap();

        assert!(refusal.ends_with(SHAPE), "{refusal}");
    }

    #[test]
    fn a_run_keeps_and_reads_only_its_newest_guidance() {
        let mut guidance = Vec::new();
        for index in 0..=MAX_GUIDANCE {
            guide(&mut guidance, format!("{STEERED} {index}"));
        }
        let mut read = guidance.clone();
        read.insert(0, OLDEST_STEER.to_owned());

        let intro = intro(GOAL, &read, &BTreeMap::new());

        assert_eq!(guidance.len(), MAX_GUIDANCE);
        assert_eq!(guidance[0], format!("{STEERED} 1"));
        assert_eq!(intro.matches("Guidance: ").count(), MAX_GUIDANCE);
        assert!(!intro.contains(OLDEST_STEER));
    }

    #[test]
    fn inputs_show_by_key_and_never_by_value() {
        let inputs = BTreeMap::from([("email".to_owned(), "ada@example.com".to_owned())]);

        let brief = brief(GOAL, &[], &inputs, &[], None);

        assert!(brief.contains("i1 = email"));
        assert!(!brief.contains("ada@example.com"));
    }
}
